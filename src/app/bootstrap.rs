//! Constructs the application, connects worker events, and shuts down account work.

use super::*;
use crate::search::Suggestion;

/// Coalesces consecutive or interleaved `Position` and `Buffered` telemetry updates
/// within a batch while preserving exact ordering around lifecycle and seek events.
pub(in crate::app) fn coalesce_player_event(batch: &mut Vec<PlayerEvent>, event: PlayerEvent) {
    match event {
        PlayerEvent::Position { track_id, seconds } => {
            if let Some(PlayerEvent::Position { seconds: prev, .. }) = batch
                .iter_mut()
                .rev()
                .take_while(|e| {
                    matches!(
                        e,
                        PlayerEvent::Position { .. } | PlayerEvent::Buffered { .. }
                    )
                })
                .find(
                    |e| matches!(e, PlayerEvent::Position { track_id: id, .. } if *id == track_id),
                )
            {
                *prev = seconds;
                return;
            }
        }
        PlayerEvent::Buffered { track_id, seconds } => {
            if let Some(PlayerEvent::Buffered { seconds: prev, .. }) = batch
                .iter_mut()
                .rev()
                .take_while(|e| {
                    matches!(
                        e,
                        PlayerEvent::Position { .. } | PlayerEvent::Buffered { .. }
                    )
                })
                .find(
                    |e| matches!(e, PlayerEvent::Buffered { track_id: id, .. } if *id == track_id),
                )
            {
                *prev = seconds;
                return;
            }
        }
        _ => {}
    }
    batch.push(event);
}

pub struct StartupData {
    home: Option<HomePrefetch>,
    library: anyhow::Result<(Store, Library)>,
}

impl StartupData {
    pub fn start(startup: Startup) -> std::io::Result<thread::JoinHandle<Self>> {
        thread::Builder::new()
            .name("library-load".into())
            .spawn(move || Self::load(|| HomePrefetch::start(startup)))
    }

    pub(super) fn load(fetch: impl FnOnce() -> Option<HomePrefetch>) -> Self {
        let mut home = None;
        let library = Store::load_with_settings(|settings| {
            crate::catalog::set_content_settings(settings);
            home = fetch();
        });
        Self { home, library }
    }
}

impl Music {
    pub(super) fn new(
        startup: Startup,
        data: Option<StartupData>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::initialize(
            startup,
            data,
            window,
            cx,
            Player::new,
            account::start_with_prefetch,
            |cx, home| {
                (
                    CatalogRequests::start(cx, home),
                    PlaybackChannels::start(cx),
                )
            },
        )
    }

    #[cfg(all(test, unix))]
    pub(in crate::app) fn new_with_workers(
        startup: Startup,
        window: &mut Window,
        cx: &mut Context<Self>,
        start_player: impl FnOnce(PlayerOptions) -> anyhow::Result<Player>,
        start_account: impl FnOnce(
            SharedSession,
        ) -> (
            async_channel::Sender<account::Command>,
            async_channel::Receiver<account::Event>,
            account::Worker,
        ),
        start_catalog: impl FnOnce(&mut Context<Self>) -> CatalogRequests,
    ) -> Self {
        Self::initialize(
            startup,
            None,
            window,
            cx,
            start_player,
            |session, _| start_account(session),
            |cx, _| {
                // A saved queue requests song details during construction, before the
                // test can replace any workers on the returned view.
                let (jobs, pending) = async_channel::bounded(1);
                let playback = PlaybackChannels {
                    playback_jobs: PlaybackJobs::capture(jobs, pending),
                    playback_generation: Default::default(),
                    radio_generation: Default::default(),
                };
                (start_catalog(cx), playback)
            },
        )
    }

    fn initialize(
        startup: Startup,
        data: Option<StartupData>,
        window: &mut Window,
        cx: &mut Context<Self>,
        start_player: impl FnOnce(PlayerOptions) -> anyhow::Result<Player>,
        start_account: impl FnOnce(
            SharedSession,
            Option<account::SessionPrefetch>,
        ) -> (
            async_channel::Sender<account::Command>,
            async_channel::Receiver<account::Event>,
            account::Worker,
        ),
        start_requests: impl FnOnce(
            &mut Context<Self>,
            Option<CatalogPrefetch>,
        ) -> (CatalogRequests, PlaybackChannels),
    ) -> Self {
        let search = Self::search_box(None, None, window, cx);
        let StartupData { home, library } = data.unwrap_or_else(|| StartupData::load(|| None));
        let (session_prefetch, catalog_prefetch, startup_cache) = match home {
            Some(prefetch) => {
                let (session, catalog, startup_cache) = prefetch.split();
                (session, Some(catalog), Some(startup_cache))
            }
            None => (None, None, None),
        };
        let restore_operation = session_prefetch
            .as_ref()
            .map(account::SessionPrefetch::operation);
        let (store, library, library_error) = match library {
            Ok((s, l)) => (Some(s), l, None),
            Err(error) => {
                let detail = error
                    .chain()
                    .map(|cause| cause.to_string())
                    .collect::<Vec<_>>()
                    .join("\n");
                // Keep any readable content choices while the damaged library is read-only.
                let content = crate::catalog::content_settings();
                let temporary = Library {
                    location: content.location,
                    restricted_mode: content.restricted,
                    ..Library::new()
                };
                (None, temporary, Some(detail))
            }
        };
        let current = library.queue.current();
        let restored = library.last_position.clone().filter(|last| {
            last.seconds > 0. && current.is_some_and(|track| track.id == last.track_id)
        });
        let position = restored.as_ref().map_or(0., |last| last.seconds);
        let store = store.map(|store| {
            let (writer, warnings) = LibraryWriter::with_initial(store, library.clone());
            cx.spawn(async move |view, cx| {
                while let Ok(warning) = warnings.recv().await {
                    if view
                        .update(cx, |view, cx| {
                            view.library_error = warning;
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
            writer
        });
        let session = auth::shared(None);
        let (account_commands, account_events, account_worker) =
            start_account(session.clone(), session_prefetch);
        let account_operation =
            (auth::ACCOUNT_LOGIN_ENABLED && startup != Startup::Guest).then(|| {
                let operation = if startup == Startup::Restore {
                    restore_operation.unwrap_or_default()
                } else {
                    Operation::default()
                };
                let command = if startup == Startup::Connect {
                    account::Command::Connect(operation.clone())
                } else {
                    account::Command::Restore(operation.clone())
                };
                let _ = account_commands.try_send(command);
                if startup == Startup::Connect {
                    AccountOperation::Connecting(
                        operation,
                        BrowserConnection::Opening { left_app: false },
                    )
                } else {
                    AccountOperation::Restoring(operation)
                }
            });
        cx.spawn(async move |view, cx| {
            while let Ok(event) = account_events.recv().await {
                if Self::update_with_window(&view, cx, |view, window, cx| {
                    view.account_event(event, window, cx)
                })
                .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let check_account_at_startup = auth::ACCOUNT_LOGIN_ENABLED
            && match startup {
                Startup::Restore => auth::Session::has_saved_account(),
                Startup::Connect => true,
                Startup::Guest => false,
            };
        let active_audio_device = library
            .audio_device
            .as_ref()
            .map(|device| device.name.clone());
        let initial_speed = library.speed_for(library.queue.current());
        let (player, player_startup_error) = match start_player(PlayerOptions {
            credentials: None,
            check_account_at_startup,
            initial_quality: library.quality,
            initial_video: library.video.then_some(library.video_quality),
            volume: library.effective_volume(),
            speed: initial_speed,
            equalizer: library.equalizer,
            audio_device: active_audio_device.clone(),
            captions: library.captions,
            caption_language: library.caption_language.clone(),
            ..Default::default()
        }) {
            Ok(p) => (Some(p), None),
            Err(e) => (None, Some(format!("{e:#}"))),
        };
        let mut error = player_startup_error.clone();
        let (artwork, loaded) = Artwork::new();
        let (catalog_requests, playback) = start_requests(cx, catalog_prefetch);
        let PlaybackChannels {
            playback_jobs,
            playback_generation,
            radio_generation,
        } = playback;
        let (queue_source, queue_events) = queue_source::Worker::start();
        cx.spawn(async move |view, cx| {
            while let Ok(event) = queue_events.recv().await {
                if view
                    .update(cx, |view, cx| view.queue_source_result(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let (track_state, track_events) = track_state::Worker::start();
        cx.spawn(async move |view, cx| {
            while let Ok(event) = track_events.recv().await {
                if view
                    .update(cx, |view, cx| {
                        let Some(pending) = view
                            .track_state_pending
                            .take_if(|pending| pending.request == event.id)
                        else {
                            return;
                        };
                        match event.result {
                            Ok(mut track)
                                if view
                                    .library
                                    .queue
                                    .current()
                                    .is_some_and(|current| current.id == track.id) =>
                            {
                                pending.replay_library_edit(&mut track);
                                apply_track_details(
                                    &mut view.library.queue,
                                    &mut view.ratings,
                                    &track,
                                    !view.sync.rating_edits.contains_key(&track.id),
                                );
                                view.overlay_ratings();
                            }
                            Ok(_) => {}
                            Err(error) => {
                                if event.session_rejected {
                                    view.refresh_session(false, cx);
                                }
                                view.error =
                                    Some(format!("Could not refresh the current song: {error}"))
                            }
                        }
                        view.notify_playback(cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let (song_text, text_events) = song_text::Worker::start();
        cx.spawn(async move |view, cx| {
            while let Ok(event) = text_events.recv().await {
                if view
                    .update(cx, |view, cx| {
                        if matches!(view.overlay_kind(), Some(Overlay::SongText { id, .. }) if *id == event.id)
                        {
                            if event.session_rejected { view.refresh_session(false, cx); }
                            if let Some(Overlay::SongText { content, .. }) = view.overlay_kind_mut()
                            {
                                *content = Some(event.result);
                            }
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |view, cx| {
            let pending_targets = Rc::new(Cell::new(window::ArtworkTargets::default()));
            let scheduled_window = Rc::new(Cell::new(None::<WindowId>));
            while let Ok(first) = loaded.recv().await {
                let pending_ref = pending_targets.clone();
                let scheduled_ref = scheduled_window.clone();
                let updated = Self::update_with_window(&view, cx, |view, mut window, cx| {
                    let mut batch_targets = window::ArtworkTargets::default();
                    let mut failed = HashMap::<_, Vec<_>>::new();
                    for item in
                        std::iter::once(first).chain(std::iter::from_fn(|| loaded.try_recv().ok()))
                    {
                        if view.artwork.needs_redraw(&item) {
                            batch_targets.merge(view.artwork_targets(
                                item.url(),
                                item.is_wash(),
                                window.as_deref(),
                                cx,
                            ));
                        } else if let Some(delay) = view.artwork.retry_in(&item) {
                            failed
                                .entry(delay)
                                .or_default()
                                .push((item.url().to_owned(), item.is_wash()));
                        }
                        for old in view.artwork.insert(item) {
                            cx.drop_image(old, window.as_deref_mut());
                        }
                    }
                    for (delay, covers) in failed {
                        Self::redraw_to_retry_artwork(covers, delay, cx);
                    }
                    if batch_targets.is_empty() {
                        return;
                    }
                    let mut merged = pending_ref.get();
                    merged.merge(batch_targets);
                    pending_ref.set(merged);
                    let Some(window) = window else {
                        scheduled_ref.set(None);
                        let targets = pending_ref.take();
                        view.notify_artwork_targets(targets, cx);
                        return;
                    };
                    let window_id = window.window_handle().window_id();
                    if scheduled_ref.get() == Some(window_id) {
                        return;
                    }
                    scheduled_ref.set(Some(window_id));
                    let weak = cx.weak_entity();
                    let pending_flush = pending_ref.clone();
                    let scheduled_flush = scheduled_ref.clone();
                    window.on_next_frame(move |_, cx| {
                        scheduled_flush.set(None);
                        let targets = pending_flush.take();
                        let _ = weak.update(cx, |view, cx| {
                            view.notify_artwork_targets(targets, cx);
                        });
                    });
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
        if let Some(player) = &player {
            let events = player.events();
            cx.spawn(async move |view, cx| {
                let mut first_event = true;
                let mut batch = Vec::new();
                while let Ok(event) = events.recv().await {
                    batch.clear();
                    coalesce_player_event(&mut batch, event);
                    while let Ok(next) = events.try_recv() {
                        coalesce_player_event(&mut batch, next);
                    }
                    if view
                        .update(cx, |view, cx| {
                            for event in batch.drain(..) {
                                if first_event
                                    && let PlayerEvent::Error {
                                        track_id: None,
                                        message,
                                        ..
                                    } = &event
                                {
                                    view.player = None;
                                    view.player_startup_error = Some(message.clone());
                                }
                                first_event = false;
                                view.player_event(event, cx);
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        let media_controls = match media_controls::MediaControls::new() {
            Ok(service) => Some(service),
            Err(failure) => {
                error.get_or_insert_with(|| failure.to_string());
                None
            }
        };
        if let Some(service) = &media_controls {
            let events = service.events();
            cx.spawn(async move |view, cx| {
                while let Ok(event) = events.recv().await {
                    match event {
                        media_controls::Event::Raise => {
                            let Some(music) = view.upgrade() else { break };
                            cx.update(|cx| show_window(music, cx));
                        }
                        media_controls::Event::Quit => cx.update(|cx| cx.quit()),
                        event => {
                            if view
                                .update(cx, |view, cx| view.desktop_event(event, cx))
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
            })
            .detach();
        }
        let music = cx.entity();
        let content_view = cx.new(|cx| MusicContent::new(music.clone(), cx));
        let player_bar = cx.new(|cx| PlayerBar::new(music.clone(), cx));
        let player_slide_view = cx.new(|_| PlayerSlide::new(music.downgrade()));
        let dragged_row = cx.new(|_| queue_panel::DraggedRow(music.downgrade()));
        let network_banner = cx.new(|cx| NetworkBanner::new(music.clone(), cx));
        let page_progress = cx.new(|cx| PageProgress::new(music.clone(), cx));
        let toast_view = cx.new(|cx| ToastView::new(music.clone(), cx));
        let stats_view = cx.new(|_| stats::StatsView::new(music.downgrade()));
        let scrollbars = cx.new(|_| Scrollbars::new(music.downgrade()));
        let mut view = Self {
            #[cfg(test)]
            renders: 0,
            #[cfg(test)]
            row_rebuilds: 0,
            #[cfg(test)]
            focus_restores: 0,
            #[cfg(test)]
            transport_calls: Cell::new(0),
            content_view,
            player_bar,
            player_slide_view,
            dragged_row,
            network_banner,
            page_progress,
            toast_view,
            stats_view,
            scrollbars,
            theme: Theme::load(),
            session,
            account: None,
            account_commands,
            account_worker: Some(account_worker),
            account_operation,
            next_session_refresh: None,
            restore_retries: 0,
            pending_mutations: HashMap::new(),
            ratings: HashMap::new(),
            account_revision: 0,
            account_generation: 0,
            history_generation: 0,
            sync: sync::SyncState::default(),
            track_state,
            track_state_pending: None,
            focus: cx.focus_handle(),
            sidebar_focus: VirtualListFocus::default(),
            queue_focus: VirtualListFocus::default(),
            search,
            search_open: false,
            route: Route::Home,
            page: Page {
                title: "Home".into(),
                ..Default::default()
            },
            rows: pages::Rows::default(),
            list_rows: Vec::new(),
            suggestions: None,
            shelf_scroll: HashMap::new(),
            shelf_heights: Vec::new(),
            hero_heading: None,
            #[cfg(test)]
            shelf_render_times: Vec::new(),
            detail_list: DetailList::new(),
            pending_detail_tabs: None,
            scroll_areas: Default::default(),
            sidebar_collapsed: false,
            guide_drawer: false,
            guide_focus: cx.focus_handle(),
            guide_toggle: cx.focus_handle().tab_index(0).tab_stop(true),
            header_logo_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            header_account_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            sidebar_playlists: Vec::new(),
            recent_playlists: Vec::new(),
            recent_save_ids: Vec::new(),
            sidebar_error: None,
            sidebar_scroll: UniformListScrollHandle::new(),
            guide_scroll_origin: None,
            back: Vec::new(),
            forward: Vec::new(),
            page_cache: VecDeque::new(),
            read_ahead: ReadAhead::default(),
            disk_page_cache: PageCache::open_default(),
            pressed_playlist: None,
            startup_cache,
            forward_page: Some(ForwardPage::new(0, 0, 0)),
            pending_navigation: None,
            opening_link: None,
            held_link: None,
            list_id: 0,
            error,
            notice: None,
            toast: None,
            autoplay_notice_open: false,
            stats_open: false,
            network: Network::Online,
            network_recheck: None,
            catalog_requests,
            playback_jobs,
            playback_generation,
            now_playing: None,
            media_pair: None,
            radio: None,
            radio_generation,
            radio_request: None,
            autoplay_seeded: false,
            autoplay_playlist_asked: false,
            pending_advance: None,
            queue_source,
            shuffle_checkpoint: None,
            autoplay_tracks: VecDeque::new(),
            autoplay_chips: Vec::new(),
            go_chord: Default::default(),
            keyboard_in_use: false,
            focus_page: false,
            card_focus: None,
            watch_pending: None,
            song_text,
            artwork,
            library,
            store,
            library_error,
            player,
            player_startup_error,
            media_controls,
            discord: None,
            seekable: false,
            captions_track: None,
            caption_tracks: Vec::new(),
            active_caption: None,
            live_track: None,
            applied_speed: initial_speed,
            video: None,
            video_release: None,
            screen_awake: None,
            player_open: false,
            open_player_on_queue: false,
            player_page_shown: false,
            player_bar_shown: false,
            player_slide: None,
            mobile_layout: false,
            sort_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            playlist_find: None,
            selected_songs: Vec::new(),
            video_fullscreen: VideoFullscreen::Off,
            fullscreen_controls: None,
            video_transparent: false,
            window_title: "YouTube Music".into(),
            window_buttons: 0.,
            #[cfg(target_os = "macos")]
            window_drag: false,
            video_error: None,
            media_clicked: None,
            active_id: None,
            interruption_retry: None,
            outage: None,
            stall_check: None,
            audio_output_reopen: None,
            audio_devices: Vec::new(),
            active_audio_device,
            sleep_timer: None,
            startup_settled: false,
            reconnected: None,
            history_track: None,
            listening: playback::listening::ListeningState::default(),
            playback: Playback::Stopped,
            position,
            pending_seek: None,
            measured_duration: restored
                .as_ref()
                .and_then(|last| Some((last.track_id.clone(), last.duration?))),
            age_restricted: None,
            buffered: None,
            buffered_redraw: None,
            player_page: PlayerPage::start(cx),
            overlay: (startup == Startup::Connect)
                .then(|| OpenOverlay::new(Overlay::SignIn { error: None })),
            settings_section: SettingsSection::General,
            settings_listed: true,
            settings_categories: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            settings_category_stop: None,
            about_controls: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            overlay_focus: cx.focus_handle(),
            page_start: cx.focus_handle(),
            menu_scroll: ScrollHandle::new(),
            overlay_scroll: ScrollHandle::new(),
            collection_header_scroll: ScrollHandle::new(),
            picker_focus: VirtualListFocus::default(),
            picker_scroll: UniformListScrollHandle::new(),
            settings_focus: cx.focus_handle(),
            settings_selection_focus: cx.focus_handle().tab_stop(true),
            quiet_menu_button: false,
            drag: None,
            seek_bounds: Rc::new(Cell::new(Bounds::default())),
            rating_bounds: Rc::new(Cell::new(Bounds::default())),
            volume_bounds: Rc::new(Cell::new(Bounds::default())),
            window_handle: None,
            window_visible: false,
            reopen_after_close: false,
            mini_player: None,
            opening_mini: None,
            window_bounds: None,
            idle_quit: None,
            #[cfg(windows)]
            notification_icon: None,
            #[cfg(target_os = "macos")]
            menu_bar: None,
            update_install_kind: InstallKind::detect(),
            update_status: UpdateStatus::Idle,
            update_dismissed: None,
            update_failures: 0,
            update_check_in_flight: None,
            update_timer: None,
            _subscriptions: Vec::new(),
        };
        view.listening.restored = restored;
        view.bind_window(window, cx);
        view.load_current_details(cx);
        view.notify_playback(cx);
        if let Some(version) = updates::unfinished_update() {
            view.show_unfinished_update(version);
        }
        if updates::auto_checks_enabled() {
            view.schedule_update_check(updates::INITIAL_DELAY, cx);
        }
        if startup != Startup::Restore || !auth::ACCOUNT_LOGIN_ENABLED {
            view.open_startup_guest_home(cx);
        }
        if view.player.is_some() {
            let music = cx.weak_entity();
            let load_player = async move |cx: &mut AsyncApp| {
                // Return temporary allocations from opening the renderer and library.
                #[cfg(all(target_os = "linux", target_env = "gnu"))]
                cx.background_executor()
                    .spawn(async { crate::player::release_freed_memory() })
                    .detach();
                let _ = music.read_with(cx, |view, _| {
                    if let Some(player) = &view.player {
                        player.load();
                    }
                });
            };
            // GPUI runs frame callbacks before drawing. Wayland may need the second
            // frame to show the window, so queue libmpv after that draw to keep
            // the renderer from waiting on the dynamic loader.
            window.on_next_frame(move |window, _| {
                window.on_next_frame(move |_, cx| cx.spawn(load_player).detach());
            });
        }
        view
    }

    /// Opens Music in a new window after the last one closed, as it was left.
    pub(in crate::app) fn attach_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.account.as_ref().map(|account| account.session.clone());
        let draft = self.mini_player.as_ref().map(|_| &self.search);
        self.search = Self::search_box(session, draft, window, cx);
        if self.mini_player.is_none()
            && let Route::Search(search) = &self.route
        {
            self.search
                .update(cx, |input, cx| input.set_query(search.query.clone(), cx));
        }
        self.search_open = false;
        self.bind_window(window, cx);
        if self
            .mini_player
            .as_ref()
            .is_some_and(|mini| mini.return_to_search)
            && !self.search_covered(window)
        {
            self.fit_search(window, cx);
            window.focus(&self.search.focus_handle(cx), cx);
        }
    }

    /// The search box listens to its window, so each window gets its own.
    fn search_box(
        session: Option<Arc<Session>>,
        draft: Option<&Entity<SearchBox>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SearchBox> {
        let search = cx.new(|cx| SearchBox::new(draft, window, cx));
        let weak = cx.weak_entity();
        let ratings = weak.clone();
        let dropdown = weak.clone();
        search.update(cx, |search, cx| {
            search.set_artwork(Box::new(move |url, size, cx| {
                weak.update(cx, |music, _| music.artwork.get(url, size))
                    .ok()
                    .flatten()
            }));
            search.set_dropdown_bounds(Rc::new(move |bounds, window, cx| {
                let _ = dropdown.update(cx, |music, _| {
                    music.set_video_cover_slot(VideoCoverSlot::SearchSuggestions, bounds, window);
                });
            }));
            search.set_rating(Box::new(move |track, cx| {
                let Some(music) = ratings.upgrade() else {
                    return Rating::Indifferent;
                };
                let music = music.read(cx);
                if music.is_liked(track) {
                    Rating::Like
                } else if is_disliked(&music.ratings, track) {
                    Rating::Dislike
                } else {
                    Rating::Indifferent
                }
            }));
            search.set_session(session, cx);
        });
        search
    }

    /// What Music keeps per window: its listeners, video surface, close handler and focus.
    fn bind_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.window_handle = Some(window.window_handle());
        self.set_window_visible(window.is_visible(), cx);
        #[cfg(windows)]
        {
            crate::os::mark_app_window(window);
            crate::os::dark_title_bar(window);
        }
        self.window_title = "YouTube Music".into();
        self.video_transparent = false;
        self.player_slide = None;
        self.idle_quit = None;
        self.artwork.set_scale(window.scale_factor());
        self.video = self
            .player
            .as_ref()
            .map(|player| player.video_attachment(window, cx));
        window.on_window_should_close(cx, window_should_close);
        let subscription =
            cx.subscribe_in(
                &self.search,
                window,
                |view, _, event, window, cx| match event {
                    SearchBoxEvent::Press(Suggestion::Item(Item::Track(track))) => {
                        view.press_song(&track.id);
                    }
                    SearchBoxEvent::Press(suggestion) => {
                        if let Some(route) = view.suggestion_route(suggestion) {
                            view.press_link(route, cx);
                        }
                    }
                    SearchBoxEvent::Submit(query) => {
                        // The web's keyboard use starts only with Tab, not typing, so
                        // the results of a typed search leave focus on the window.
                        view.keyboard_in_use = false;
                        if !view.follow_link(query.clone(), cx) {
                            view.search_for(query.clone(), cx);
                        }
                        window.focus(&view.focus, cx);
                    }
                    SearchBoxEvent::Open(item) => {
                        window.focus(&view.focus, cx);
                        view.open_related(item, cx);
                    }
                    SearchBoxEvent::SessionRejected(session) => {
                        if view
                            .account
                            .as_ref()
                            .is_some_and(|account| Arc::ptr_eq(&account.session, session))
                        {
                            view.refresh_session(false, cx);
                        }
                    }
                    SearchBoxEvent::RemoveHistory(token) => {
                        if !view.mutate(
                            Mutation::RemoveSearchHistory {
                                token: token.clone(),
                            },
                            cx,
                        ) {
                            view.search_history_kept(token, cx);
                        }
                    }
                    SearchBoxEvent::Like(track) => view.toggle_like(track, cx),
                    SearchBoxEvent::Dislike(track) => {
                        // The web answers a guest with a sign-in prompt rather than opening sign-in.
                        if view.account.is_none() {
                            view.notice = Some("Sign in to dislike songs".into());
                            cx.notify();
                            return;
                        }
                        view.toggle_dislike(track, window, cx);
                    }
                    SearchBoxEvent::Menu(item) => view.open_related_menu(item, window, cx),
                    SearchBoxEvent::Blur => {
                        window.focus(&view.focus, cx);
                        view.close_narrow_search(cx);
                    }
                    SearchBoxEvent::Collapse => view.close_narrow_search(cx),
                },
            );
        let activation = cx.observe_window_activation(window, |view, window, cx| {
            let active = window.is_window_active();
            if !active && view.cancel_drag(window, cx) {
                cx.notify();
            }
            view.update_account_on_activation(active, cx);
            // Settings is another window, so a change there is seen on the way back.
            #[cfg(windows)]
            if active {
                motion::follow_system(cx);
            }
        });
        let visibility = cx.observe_window_visibility(window, |view, visibility, window, cx| {
            view.set_window_visible(visibility.is_visible(), cx);
            if let Some(video) = &view.video {
                video.set_hidden(!visibility.is_visible() || view.video_release.is_some());
            }
            if !visibility.is_visible() && view.cancel_drag(window, cx) {
                cx.notify();
            }
            if visibility.is_visible() && view.player_open && view.library.video {
                cx.notify();
            }
        });
        let focus_lost = cx.on_focus_lost(window, Self::restore_keyboard_focus);
        let mut viewport = window.viewport_size();
        let rescale = cx.observe_window_bounds(window, move |view, window, cx| {
            // A resize can move a slider or song under a stationary pointer.
            if viewport != window.viewport_size() {
                viewport = window.viewport_size();
                view.cancel_drag(window, cx);
                if view.search.read(cx).has_focus(window, cx) {
                    view.fit_search(window, cx);
                }
            }
            view.artwork.set_scale(window.scale_factor());
            view.window_bounds = Some(lifecycle::restorable_bounds(window, view.window_bounds));
        });
        // GPUI sets the system's title bar color once this callback returns.
        #[cfg(windows)]
        let title_bar = cx.observe_window_appearance(window, |_, window, cx| {
            cx.spawn_in(window, async |_, cx| {
                let _ = cx.update(|window, _| crate::os::dark_title_bar(window));
            })
            .detach();
        });
        #[cfg(target_os = "macos")]
        let window_buttons = cx.observe_window_bounds(window, Self::track_window_buttons);
        #[cfg(target_os = "macos")]
        self.track_window_buttons(window, cx);
        self._subscriptions = vec![
            subscription,
            activation,
            visibility,
            focus_lost,
            rescale,
            #[cfg(windows)]
            title_bar,
            #[cfg(target_os = "macos")]
            window_buttons,
        ];
        window.focus(&self.focus, cx);
    }

    /// Applies a worker reply, with the window while it is open. The worker loops run on
    /// the app rather than the window, so a reply that needs no window never waits for one.
    pub(in crate::app) fn update_with_window<R>(
        view: &WeakEntity<Self>,
        cx: &mut AsyncApp,
        update: impl FnOnce(&mut Self, Option<&mut Window>, &mut Context<Self>) -> R,
    ) -> anyhow::Result<R> {
        let handle = view.read_with(cx, |music, cx| {
            music
                .window_handle
                .filter(|handle| cx.windows().contains(handle))
        })?;
        match handle {
            Some(handle) => handle.update(cx, |_, window, cx| {
                view.update(cx, |music, cx| update(music, Some(window), cx))
            })?,
            None => view.update(cx, |music, cx| update(music, None, cx)),
        }
    }
}

impl Drop for Music {
    fn drop(&mut self) {
        self.finish_listening(false);
        if self.shuffle_checkpoint.is_some() {
            self.save();
        }
        if let Some(
            AccountOperation::Connecting(operation, _)
            | AccountOperation::Restoring(operation)
            | AccountOperation::Refreshing { operation, .. }
            | AccountOperation::Activating { operation, .. },
        ) = &self.account_operation
        {
            operation.cancel();
        }
        // The window is gone, so the music stops while the last reports go out.
        if let Some(player) = &self.player {
            player.quit();
        }
        if let Some(worker) = self.account_worker.take()
            && let Err(error) = worker.finish()
        {
            eprintln!("Could not finish account cleanup: {error:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::coalesce_player_event;
    use crate::player::PlayerEvent;

    #[test]
    fn coalesce_player_event_collapses_telemetry_runs_without_reordering_lifecycle_events() {
        let mut batch = Vec::new();
        for i in 0..25 {
            coalesce_player_event(
                &mut batch,
                PlayerEvent::Position {
                    track_id: 1,
                    seconds: i as f64 * 0.1,
                },
            );
            coalesce_player_event(
                &mut batch,
                PlayerEvent::Buffered {
                    track_id: 1,
                    seconds: 10. + i as f64 * 0.2,
                },
            );
        }
        assert_eq!(batch.len(), 2);
        assert!(matches!(
            batch[0],
            PlayerEvent::Position {
                track_id: 1,
                seconds
            } if (seconds - 2.4).abs() < 1e-9
        ));
        assert!(matches!(
            batch[1],
            PlayerEvent::Buffered {
                track_id: 1,
                seconds
            } if (seconds - 14.8).abs() < 1e-9
        ));

        // Lifecycle events form a barrier so before/after positions stay ordered.
        coalesce_player_event(
            &mut batch,
            PlayerEvent::Paused {
                track_id: 1,
                paused: true,
            },
        );
        coalesce_player_event(
            &mut batch,
            PlayerEvent::Position {
                track_id: 1,
                seconds: 2.5,
            },
        );
        coalesce_player_event(
            &mut batch,
            PlayerEvent::Position {
                track_id: 1,
                seconds: 2.6,
            },
        );
        coalesce_player_event(
            &mut batch,
            PlayerEvent::Position {
                track_id: 2,
                seconds: 0.1,
            },
        );
        assert_eq!(batch.len(), 5);
        assert!(matches!(
            batch[2],
            PlayerEvent::Paused {
                track_id: 1,
                paused: true
            }
        ));
        assert!(matches!(
            batch[3],
            PlayerEvent::Position {
                track_id: 1,
                seconds
            } if (seconds - 2.6).abs() < 1e-9
        ));
        assert!(matches!(
            batch[4],
            PlayerEvent::Position {
                track_id: 2,
                seconds
            } if (seconds - 0.1).abs() < 1e-9
        ));
    }
}
