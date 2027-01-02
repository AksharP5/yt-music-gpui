//! Account lifecycle, refresh/recovery, remote mutations, and synchronized song state.

use super::*;

pub(in crate::app) enum AccountOperation {
    Restoring(Operation),
    RestoreFailed,
    Refreshing {
        operation: Operation,
        retry_change: bool,
        resume: Option<PlaybackIntent>,
    },
    RefreshFailed {
        resume: Option<PlaybackIntent>,
    },
    Connecting(Operation, BrowserConnection),
    Activating {
        operation: Operation,
        resume: Option<PlaybackIntent>,
    },
    Disconnecting(Operation),
    DisconnectFailed,
}

impl AccountOperation {
    pub(in crate::app) fn pending_playback(&mut self) -> Option<&mut Option<PlaybackIntent>> {
        match self {
            Self::Refreshing { resume, .. }
            | Self::Activating { resume, .. }
            | Self::RefreshFailed { resume } => Some(resume),
            _ => None,
        }
    }
}
pub(in crate::app) enum BrowserConnection {
    Opening {
        left_app: bool,
    },
    /// Waiting for the user to accept another browser, or dismiss the dialog.
    Offered(auth::BrowserOffer),
    Ready(auth::BrowserProfile),
    Reading(auth::BrowserProfile),
}

pub(super) enum RatingEdit {
    Pending(Option<Rating>),
    Settled,
}

/// Preserve confirmed edits made after a song read was submitted.
pub(super) struct PendingSongRead<T> {
    pub request: T,
    library_edits: HashMap<String, (Track, bool)>,
    protected_ratings: HashSet<String>,
}

impl<T> PendingSongRead<T> {
    pub fn new(request: T) -> Self {
        Self {
            request,
            library_edits: HashMap::new(),
            protected_ratings: HashSet::new(),
        }
    }

    fn confirm_library_edit(&mut self, track: &Track, save: bool) {
        self.library_edits
            .insert(track.id.clone(), (track.clone(), save));
    }

    pub(super) fn protects_rating(&self, id: &str) -> bool {
        self.protected_ratings.contains(id)
    }

    pub fn replay_library_edit(&self, track: &mut Track) {
        if let Some((edited, save)) = self.library_edits.get(&track.id) {
            track.details.set_library_from(&edited.details, Some(*save));
        }
    }
}

fn requested_rating(mutation: &Mutation) -> Option<(Rating, Option<Rating>)> {
    match mutation {
        Mutation::RateSong { track, rating } => Some((*rating, track.details.rating)),
        _ => None,
    }
}

impl Music {
    pub(in crate::app) fn clear_account_state(&mut self, cx: &mut Context<Self>) {
        self.finish_listening(false);
        self.next_session_refresh = None;
        self.sync = sync::SyncState::default();
        self.clear_suggestions();
        self.page_cache.clear();
        self.read_ahead.clear();
        self.forward.clear();
        self.forward_page = None;
        self.catalog_requests.reset_account(
            self.account.as_ref().map(|account| &account.session),
            self.account_revision.wrapping_add(1),
        );
        self.sidebar_playlists.clear();
        self.recent_playlists.clear();
        self.recent_save_ids.clear();
        self.sidebar_scroll = UniformListScrollHandle::new();
        self.sidebar_error = None;
        self.queue_source.cancel();
        self.pending_advance = None;
        let session = self
            .account
            .as_ref()
            .map(|connection| connection.session.clone());
        self.search
            .update(cx, |search, cx| search.set_session(session, cx));
        self.ratings.clear();
        self.detail_list = DetailList::new();
        self.shelf_scroll.clear();
        self.account_revision = self.account_revision.wrapping_add(1);
        self.track_state.cancel();
        self.track_state_pending = None;
        self.history_track = None;
        self.song_text.cancel();
        self.player_page.reset_account();
        self.pending_mutations.clear();
        if self
            .toast
            .as_ref()
            .is_some_and(|toast| toast.action.is_some() || toast.edit_error_for.is_some())
        {
            self.toast = None;
        }
        self.playback_generation.fetch_add(1, Ordering::Relaxed);
        self.discard_pending_watch();
        if let Some(collection) = &mut self.library.queue.collection {
            collection.clear_actions();
        }
        self.library.queue.radio_shuffle = None;
        self.reset_radio();
        self.discard_pending_playback();
        self.now_playing = None;
        self.media_pair = None;
        self.age_restricted = None;
        self.drop_overlay(cx);
        self.library.clear_saved_actions();
        self.library.queue.clear_account_state();
        crate::library::clear_track_accounts(&mut self.library.recent);
        self.library.liked.clear_account_state();
    }

    pub(in crate::app) fn finish_account_playback(
        &mut self,
        intent: Option<PlaybackIntent>,
        same_account: bool,
        cx: &mut Context<Self>,
    ) {
        match intent {
            Some(PlaybackIntent::Track(resume))
                if self
                    .library
                    .queue
                    .current()
                    .is_some_and(|track| track.id == resume.video_id) =>
            {
                // A mix belongs to its song, so another account starts the same one.
                let same_queue = same_account
                    || self
                        .library
                        .queue
                        .current()
                        .is_some_and(|track| resume.watch == track.mix().details.watch);
                if same_queue
                    && let Some(index) = self.library.queue.index
                    && self.library.queue.tracks[index].details.watch != resume.watch
                {
                    self.library.queue.track_mut(index).details.watch = resume.watch;
                }
                if let Some(intent) = resume.advance {
                    if same_queue && resume.mode == WatchMode::Issued {
                        self.pending_advance = Some(PendingAdvance::Queue {
                            intent,
                            failed_at: None,
                        });
                        self.playback = intent.waiting_playback();
                        if let Some(track) = self.library.queue.current().cloned() {
                            self.playback_request(
                                PlaybackQuery::Watch {
                                    track: Box::new(track),
                                    mode: WatchMode::Issued,
                                },
                                cx,
                            );
                        }
                    } else {
                        self.finish_account_playback(
                            Some(PlaybackIntent::Advance(intent)),
                            same_account,
                            cx,
                        );
                    }
                } else {
                    self.play_current_at(
                        resume.position,
                        resume.paused,
                        if same_queue {
                            resume.mode
                        } else {
                            WatchMode::Details
                        },
                        cx,
                    );
                    if !resume.record_history {
                        self.history_track = self.active_id;
                    }
                }
            }
            Some(PlaybackIntent::Queue {
                mut query,
                paused,
                advance,
            }) => {
                if !same_account && let PlaybackQuery::Collection(collection) = &mut query {
                    collection.clear_actions();
                }
                let additions = self.library.queue.additions.take();
                self.start_queue_with_pause(query, paused, cx);
                self.library.queue.additions = additions;
                if self.watch_pending.is_some()
                    && let Some(intent) = advance
                {
                    self.advance_queue(intent, cx);
                }
            }
            Some(PlaybackIntent::Advance(intent)) => {
                self.advance_queue(intent, cx);
            }
            _ if self.active_id.is_none() => self.playback = Playback::Stopped,
            _ => {}
        }
        self.prefetch_queue(cx);
    }

    /// Whether an account is about to replace the page on screen and the queue's session.
    pub(in crate::app) fn account_starting(&self) -> bool {
        matches!(
            self.account_operation,
            Some(AccountOperation::Restoring(_) | AccountOperation::Activating { .. })
        )
    }

    /// Fills a blank Home and follows a link that waited for the account.
    fn resume_browsing(&mut self, cx: &mut Context<Self>) {
        self.load_guest_home(cx);
        if !self.account_starting()
            && let Some(link) = self.held_link.take()
        {
            self.follow_link(link, cx);
        }
    }

    fn load_guest_home(&mut self, cx: &mut Context<Self>) {
        if self.account.is_none()
            && self.rows.is_empty()
            && self.route.is_home()
            && !self.catalog_requests.is_loading(CatalogTarget::Page)
            && !self.account_starting()
        {
            let cached = (!matches!(
                self.account_operation,
                Some(AccountOperation::RestoreFailed)
            ))
            .then(|| self.take_startup_guest_home(false))
            .flatten();
            if let Some(cached) = cached {
                self.hydrate_disk_page(cached);
                self.request(Query::Revalidate(Box::new(Query::Home)), cx);
            } else {
                self.request(Query::Home, cx);
            }
        }
    }

    /// Takes back what playback is waiting on, to ask for it again under the session to come.
    /// Songs added to the queue in the meantime stay for the queue that replaces it.
    fn hold_pending_playback(&mut self, record_history: bool) -> Option<PlaybackIntent> {
        let advance = self.pending_advance.take().map(PendingAdvance::intent);
        let pending_query = self.watch_pending.take().map(|pending| pending.request);
        if pending_query.is_some() {
            self.playback_generation.fetch_add(1, Ordering::Relaxed);
            self.discard_pending_playback();
        }
        match pending_query {
            Some(PlaybackQuery::Watch {
                track,
                mode: WatchMode::Issued,
            }) => Some(PlaybackIntent::Track(PlaybackResume {
                video_id: track.id,
                position: Some(self.playback_position()),
                paused: self.playback.is_paused(),
                mode: WatchMode::Issued,
                watch: track.details.watch,
                record_history,
                advance,
            })),
            Some(query) if query.replaces_queue() => Some(PlaybackIntent::Queue {
                query,
                paused: self.playback.is_paused(),
                advance,
            }),
            _ => advance.map(PlaybackIntent::Advance),
        }
    }

    pub(in crate::app) fn refresh_session(
        &mut self,
        retry_change: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(AccountOperation::Refreshing {
            retry_change: pending,
            ..
        }) = &mut self.account_operation
        {
            *pending |= retry_change;
            return false;
        }
        if self
            .account_operation
            .as_ref()
            .is_some_and(|operation| !matches!(operation, AccountOperation::RefreshFailed { .. }))
            || self
                .next_session_refresh
                .is_some_and(|deadline| Instant::now() < deadline)
        {
            return false;
        }
        let Some(account) = &self.account else {
            return false;
        };
        let operation = Operation::default();
        let command = account::Command::Refresh {
            operation: operation.clone(),
            expected: account.session.clone(),
        };
        let pending = self.hold_pending_playback(false);
        let resume = match &mut self.account_operation {
            Some(AccountOperation::RefreshFailed { resume }) => resume.take(),
            _ => None,
        }
        .or(pending);
        if let Some(intent) = &resume {
            self.playback = intent.waiting_playback();
            self.stop_stream();
        }
        self.next_session_refresh = Some(Instant::now() + Duration::from_secs(60));
        match self.account_commands.try_send(command) {
            Ok(()) => {
                self.account_operation = Some(AccountOperation::Refreshing {
                    operation,
                    retry_change,
                    resume,
                });
                self.notice = Some("Reconnecting account…".into());
            }
            Err(_) => {
                if self.active_id.is_none() {
                    self.playback = Playback::Stopped;
                }
                self.account_operation = Some(AccountOperation::RefreshFailed { resume });
                self.error =
                    Some("Could not reconnect. Choose Switch account in your profile menu.".into());
            }
        }
        self.publish_desktop();
        cx.notify();
        true
    }

    pub(super) fn update_account_on_activation(&mut self, active: bool, cx: &mut Context<Self>) {
        if !active {
            if let Some(AccountOperation::Connecting(_, BrowserConnection::Opening { left_app })) =
                &mut self.account_operation
            {
                *left_app = true;
            }
            return;
        }
        if matches!(
            self.account_operation,
            Some(AccountOperation::Connecting(_, BrowserConnection::Ready(_)))
        ) {
            self.read_browser_account(cx);
        } else if self.account.is_some()
            && self.account_operation.is_none()
            && sync::needs_refresh(
                self.sync.refreshed_at.max(self.sync.page_fetched_at),
                Instant::now(),
            )
            && !self.catalog_requests.is_loading(CatalogTarget::Page)
        {
            self.refresh_remote(cx);
        }
    }

    pub(in crate::app) fn read_browser_account(&mut self, cx: &mut Context<Self>) {
        let Some(AccountOperation::Connecting(operation, BrowserConnection::Ready(profile))) =
            &self.account_operation
        else {
            return;
        };
        let operation = operation.clone();
        let profile = profile.clone();
        match self
            .account_commands
            .try_send(account::Command::ReadBrowser {
                operation: operation.clone(),
                profile: profile.clone(),
            }) {
            Ok(()) => {
                self.account_operation = Some(AccountOperation::Connecting(
                    operation,
                    BrowserConnection::Reading(profile),
                ));
                self.set_sign_in_error(None);
                self.notice = None;
            }
            Err(_) => {
                self.set_sign_in_error(Some("Could not check your sign-in. Try again.".into()))
            }
        }
        cx.notify();
    }

    pub(in crate::app) fn connect_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !auth::ACCOUNT_LOGIN_ENABLED {
            self.error = Some("Sign-in on this system is coming soon.".into());
            cx.notify();
            return;
        }
        if matches!(
            self.account_operation,
            Some(AccountOperation::Connecting(_, BrowserConnection::Ready(_)))
        ) {
            self.read_browser_account(cx);
            return;
        }
        if matches!(
            self.account_operation,
            Some(AccountOperation::RestoreFailed | AccountOperation::RefreshFailed { .. })
        ) {
            if self.active_id.is_none() {
                self.playback = Playback::Stopped;
            }
            self.account_operation = None;
        }
        let offer = match &self.account_operation {
            Some(AccountOperation::Connecting(_, BrowserConnection::Offered(offer))) => {
                Some(offer.clone())
            }
            Some(_) => return,
            None => None,
        };
        // Signing in by hand replaces any pending retry of the saved account.
        self.restore_retries = 0;
        if !matches!(self.overlay_kind(), Some(Overlay::SignIn { .. })) {
            self.open_overlay(Overlay::SignIn { error: None }, window, cx);
        }
        let operation = Operation::default();
        let command = match offer {
            Some(offer) => account::Command::ConnectOffered {
                operation: operation.clone(),
                offer,
            },
            None => account::Command::Connect(operation.clone()),
        };
        match self.account_commands.try_send(command) {
            Ok(()) => {
                self.account_operation = Some(AccountOperation::Connecting(
                    operation,
                    BrowserConnection::Opening { left_app: false },
                ));
                self.set_sign_in_error(None);
                self.notice = None;
            }
            Err(_) => self.set_sign_in_error(Some("Could not start sign-in. Try again.".into())),
        }
        self.publish_desktop();
        cx.notify();
    }

    /// Try the saved account again after a restore that couldn't reach YouTube,
    /// waiting 2, 4, 8 … seconds up to a minute between attempts.
    fn retry_restore(&mut self, error: String, cx: &mut Context<Self>) {
        const ATTEMPTS: u32 = 15;
        if self.restore_retries >= ATTEMPTS {
            return;
        }
        self.restore_retries += 1;
        let attempt = self.restore_retries;
        let delay = Duration::from_secs((1u64 << attempt).min(60));
        cx.spawn(async move |view, cx| {
            cx.background_executor().timer(delay).await;
            let _ = view.update(cx, |view, cx| {
                if view.restore_retries != attempt
                    || view.account.is_some()
                    || !matches!(
                        view.account_operation,
                        Some(AccountOperation::RestoreFailed)
                    )
                {
                    return;
                }
                let operation = Operation::default();
                if view
                    .account_commands
                    .try_send(account::Command::Restore(operation.clone()))
                    .is_err()
                {
                    return;
                }
                view.account_operation = Some(AccountOperation::Restoring(operation));
                if view.error.as_ref() == Some(&error) {
                    view.error = None;
                }
                view.publish_desktop();
                cx.notify();
            });
        })
        .detach();
    }

    fn set_sign_in_error(&mut self, error: Option<String>) {
        if let Some(Overlay::SignIn { error: current }) = self.overlay_kind_mut() {
            *current = error;
        }
    }

    pub(in crate::app) fn cancel_connection(&mut self, cx: &mut Context<Self>) {
        let refreshing = matches!(
            self.account_operation,
            Some(AccountOperation::Refreshing { .. })
        );
        let Some(
            AccountOperation::Connecting(operation, _)
            | AccountOperation::Restoring(operation)
            | AccountOperation::Refreshing { operation, .. },
        ) = self.account_operation.as_ref()
        else {
            return;
        };
        if !matches!(
            self.account_operation,
            Some(AccountOperation::Connecting(..))
        ) {
            self.error = None;
        }
        operation.cancel();
        self.catalog_requests.discard_restore();
        if let Ok(mut session) = self.session.write() {
            *session = self.account.as_ref().map(|account| account.session.clone());
        }
        self.account_operation =
            refreshing.then_some(AccountOperation::RefreshFailed { resume: None });
        if refreshing && self.active_id.is_none() {
            self.playback = Playback::Stopped;
        }
        self.notice = None;
        self.resume_browsing(cx);
        self.publish_desktop();
        cx.notify();
    }

    /// YouTube refused to forget a recent search: it goes back into the dropdown.
    pub(in crate::app) fn search_history_kept(&mut self, token: &str, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| {
            search.settle_history_removal(token, false, cx)
        });
        self.show_toast("Couldn't remove from search history", cx);
    }

    pub(in crate::app) fn mutate(&mut self, mutation: Mutation, cx: &mut Context<Self>) -> bool {
        // Nothing else retries a failed reconnect, so an edit asks for one, as Play does.
        if matches!(
            self.account_operation,
            Some(AccountOperation::RefreshFailed { .. })
        ) {
            self.error = None;
            self.next_session_refresh = None;
            self.refresh_session(true, cx);
        }
        match self.account_operation {
            // The dialog that sent the edit stays open, so it says why. Once connected,
            // the reconnect asks for the edit again.
            Some(AccountOperation::Refreshing { .. }) => {
                self.refresh_session(true, cx);
                self.error =
                    Some("Reconnecting your account. Try again once it's connected.".into());
                cx.notify();
                return false;
            }
            // The reconnect could not start and already says so.
            Some(AccountOperation::RefreshFailed { .. }) => return false,
            _ => {}
        }
        if self.account_operation.is_some() {
            self.error = Some("Finish the account change before saving edits.".into());
            cx.notify();
            return false;
        }
        let Some(connection) = &self.account else {
            return false;
        };
        let key = mutation.key();
        let rating = requested_rating(&mutation);
        // YouTube applies edits to one playlist or song in the order they arrive.
        if let Some(waiting) = self.pending_mutations.get_mut(&key) {
            // The heart answers every click; only the newest rating still has to be sent.
            let newest = rating.and_then(|_| {
                waiting
                    .iter_mut()
                    .find(|queued| matches!(queued, Mutation::RateSong { .. }))
            });
            if let Some(newest) = newest {
                *newest = mutation;
            } else {
                waiting.push_back(mutation);
            }
            if let Some((rating, previous)) = rating {
                self.preview_rating(&key, rating, previous);
                cx.notify();
            }
            return true;
        }
        let submitted = match self.account_commands.try_send(account::Command::Apply {
            session: connection.session.clone(),
            mutation: Box::new(mutation),
        }) {
            Ok(()) => {
                self.pending_mutations.entry(key.clone()).or_default();
                self.error = self.sync.page_error.clone();
                self.sync.playlist_metadata_error = None;
                true
            }
            Err(async_channel::TrySendError::Full(_)) => {
                self.error = Some("Too many pending changes. Wait for them to finish.".into());
                false
            }
            Err(async_channel::TrySendError::Closed(_)) => {
                self.error =
                    Some("The account connection stopped. Restart the app to reconnect.".into());
                false
            }
        };
        if submitted
            && self
                .toast
                .as_ref()
                .is_some_and(|toast| toast.edit_error_for.as_ref() == Some(&key))
        {
            self.dismiss_toast(cx);
        }
        if submitted && let Some((rating, previous)) = rating {
            self.preview_rating(&key, rating, previous);
            if rating == Rating::Dislike
                && self
                    .library
                    .queue
                    .current()
                    .is_some_and(|current| current.id == key)
            {
                self.next(false, cx);
            }
        }
        cx.notify();
        submitted
    }

    fn preview_rating(&mut self, id: &str, rating: Rating, fallback: Option<Rating>) {
        if !matches!(self.sync.rating_edits.get(id), Some(RatingEdit::Pending(_))) {
            let previous = self.ratings.get(id).copied().or(fallback);
            self.sync
                .rating_edits
                .insert(id.into(), RatingEdit::Pending(previous));
        }
        self.set_rating(id, Some(rating));
    }

    fn finish_rating(&mut self, id: &str, rejected: bool) {
        if let Some(edit) = self.sync.rating_edits.get_mut(id)
            && let RatingEdit::Pending(previous) = std::mem::replace(edit, RatingEdit::Settled)
            && rejected
        {
            self.set_rating(id, previous);
        }
    }

    pub(in crate::app) fn disconnect_account(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.account_operation,
            Some(AccountOperation::Disconnecting(_))
        ) {
            return;
        }
        if let Some(
            AccountOperation::Connecting(operation, _)
            | AccountOperation::Restoring(operation)
            | AccountOperation::Refreshing { operation, .. }
            | AccountOperation::Activating { operation, .. },
        ) = self.account_operation.take()
        {
            operation.cancel();
        }
        if let Ok(mut session) = self.session.write() {
            *session = None;
        }
        self.account = None;
        self.startup_cache = None;
        self.disk_page_cache.wipe();
        self.clear_account_state(cx);
        self.notice = Some("Signing out…".into());
        self.error = None;
        let playback = self
            .player
            .as_ref()
            .map(Player::clear_credentials)
            .transpose()
            .map_err(|error| format!("{error:#}"));
        if self.active_id.is_some() {
            self.keep_stopped_position();
        }
        self.retire_stream();
        self.playback = Playback::Stopped;
        self.open_account_home(cx);
        self.detail_list = DetailList::new();
        self.shelf_scroll.clear();
        let operation = Operation::default();
        if self
            .account_commands
            // Sign-out supersedes a queued edit if the bounded queue is full.
            .force_send(account::Command::Disconnect {
                operation: operation.clone(),
                playback,
            })
            .is_err()
        {
            self.account_operation = Some(AccountOperation::DisconnectFailed);
            self.notice = None;
            self.error = Some("Account access stopped. The account worker could not confirm sign-out cleanup. Restart the app and try again.".into());
        } else {
            self.account_operation = Some(AccountOperation::Disconnecting(operation));
        }
        self.publish_desktop();
        cx.notify();
    }

    fn renew_read_continuations(&mut self, expected: &Arc<Session>, next: &Arc<Session>) {
        for page in std::iter::once(&mut self.page).chain(
            self.back
                .iter_mut()
                .chain(&mut self.forward)
                .filter_map(|state| state.page.as_mut().map(Arc::make_mut)),
        ) {
            page.renew_read_continuations(expected, next);
        }
        Continuation::renew_optional(&mut self.sync.sidebar_continuation, expected, next);
    }

    pub(in crate::app) fn refresh_remote(&mut self, cx: &mut Context<Self>) {
        let watch = &mut self.watch_pending;
        self.sync.rating_edits.retain(|id, edit| {
            if matches!(edit, RatingEdit::Pending(_)) {
                return true;
            }
            // The new reads may report newer values. An outstanding Watch
            // must keep the rating until it returns or is superseded.
            if let Some(watch) = watch {
                watch.protected_ratings.insert(id.clone());
            }
            false
        });
        self.sync.refreshed_at = Some(Instant::now());
        self.revalidate_page(cx);
        self.request(Query::Revalidate(Box::new(Query::SidebarPlaylists)), cx);
        self.refresh_current_account(cx);
    }

    pub(in crate::app) fn refresh_current_account(&mut self, cx: &mut Context<Self>) {
        let Some(account) = &self.account else { return };
        let Some(track) = self.library.queue.current().cloned() else {
            return;
        };
        match self.track_state.load(track, account.session.clone()) {
            Ok(id) => self.track_state_pending = Some(PendingSongRead::new(id)),
            Err(error) => {
                self.track_state_pending = None;
                self.error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    // A reconnect started by a rejected edit answers in the dialog while it is still open.
    fn report_connection(&mut self, retry_change: bool, failure: Option<String>) {
        let message = failure.or_else(|| {
            retry_change.then(|| "Your account is connected. Retry the failed change.".into())
        });
        if retry_change
            && let Some(overlay) = &mut self.overlay
            && overlay.submission_error.is_some()
        {
            overlay.submission_error = message;
        } else {
            self.error = message;
        }
    }

    /// Whether the listener is typing a search or opening a page, which a late reply must not
    /// interrupt by opening its own.
    fn going_elsewhere(&self, cx: &App) -> bool {
        self.search.read(cx).is_open() || self.pending_navigation.is_some()
    }

    pub(in crate::app) fn account_event(
        &mut self,
        event: account::Event,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        match event {
            account::Event::RestoreLoaded { operation, session } => {
                if !operation.is_cancelled()
                    && matches!(&self.account_operation, Some(AccountOperation::Restoring(active)) if active.matches(&operation))
                {
                    self.catalog_requests.restore(
                        session,
                        self.account_revision.wrapping_add(1),
                        self.account_generation,
                        self.history_generation,
                    );
                }
            }
            account::Event::RestoreUnreachable { operation, error } => {
                if !matches!(&self.account_operation, Some(AccountOperation::Restoring(active)) if active.matches(&operation))
                {
                    return;
                }
                self.account_event(
                    account::Event::Connected {
                        operation,
                        result: Err(error.clone()),
                        save_session: false,
                    },
                    window.as_deref_mut(),
                    cx,
                );
                self.retry_restore(error, cx);
            }
            account::Event::BrowserReady { operation, result } => {
                let returned = match &self.account_operation {
                    Some(AccountOperation::Connecting(
                        active,
                        BrowserConnection::Opening { left_app },
                    )) if active.matches(&operation) => {
                        *left_app
                            && window
                                .as_ref()
                                .is_some_and(|window| window.is_window_active())
                    }
                    _ => return,
                };
                self.notice = None;
                match result {
                    Ok(profile) => {
                        self.account_operation = Some(AccountOperation::Connecting(
                            operation,
                            BrowserConnection::Ready(profile),
                        ));
                        if returned {
                            self.read_browser_account(cx);
                        }
                    }
                    Err(error) => {
                        self.account_operation = None;
                        self.set_sign_in_error(Some(error));
                    }
                }
            }
            account::Event::BrowserOffered { operation, offer } => {
                if !matches!(&self.account_operation, Some(AccountOperation::Connecting(active, BrowserConnection::Opening { .. })) if active.matches(&operation))
                {
                    return;
                }
                self.account_operation = Some(AccountOperation::Connecting(
                    operation,
                    BrowserConnection::Offered(offer),
                ));
            }
            account::Event::AccountPreview { operation, result } => {
                let Some(AccountOperation::Connecting(active, BrowserConnection::Reading(profile))) =
                    &self.account_operation
                else {
                    return;
                };
                if !active.matches(&operation) {
                    return;
                }
                let profile = profile.clone();
                self.notice = None;
                match result {
                    Ok(connection) => {
                        self.drop_overlay(cx);
                        self.account_event(
                            account::Event::Connected {
                                operation,
                                result: Ok(Some(connection)),
                                save_session: true,
                            },
                            window.as_deref_mut(),
                            cx,
                        );
                    }
                    Err(error) => {
                        self.set_sign_in_error(Some(error));
                        self.account_operation = Some(AccountOperation::Connecting(
                            operation,
                            BrowserConnection::Ready(profile),
                        ));
                    }
                }
            }
            account::Event::Disconnected { operation, result } => {
                if !matches!(&self.account_operation, Some(AccountOperation::Disconnecting(active)) if active.matches(&operation))
                {
                    return;
                }
                self.account_operation = None;
                self.notice = None;
                match result {
                    Ok(()) => {
                        self.notice = Some("Signed out of YouTube Music".into());
                    }
                    Err(error) => {
                        self.account_operation = Some(AccountOperation::DisconnectFailed);
                        self.error = Some(error);
                    }
                }
            }
            account::Event::Connected {
                operation,
                result,
                save_session,
            } => {
                let (restoring, renewing, retry_change, pending) = match &mut self.account_operation
                {
                    Some(AccountOperation::Restoring(active)) if active.matches(&operation) => {
                        (true, false, false, None)
                    }
                    Some(AccountOperation::Refreshing {
                        operation: active,
                        retry_change,
                        resume,
                    }) if active.matches(&operation) => (false, true, *retry_change, resume.take()),
                    Some(AccountOperation::Connecting(active, BrowserConnection::Reading(_)))
                        if active.matches(&operation) =>
                    {
                        (false, false, false, None)
                    }
                    _ => return,
                };
                if !matches!(&result, Ok(Some(connection)) if self.catalog_requests.restoring_session_is(&connection.session))
                {
                    self.catalog_requests.discard_restore();
                }
                let pending = pending.or_else(|| {
                    renewing
                        .then(|| self.pending_advance.take().map(PendingAdvance::intent))
                        .flatten()
                        .map(PlaybackIntent::Advance)
                });
                match result {
                    Ok(Some(connection)) => {
                        if renewing
                            && self.account.as_ref().is_some_and(|account| {
                                Arc::ptr_eq(&account.session, &connection.session)
                            })
                        {
                            self.account_operation = None;
                            self.notice = None;
                            self.report_connection(retry_change, None);
                            if let Err(error) = self
                                .queue_source
                                .renew_session(&connection.session, connection.session.clone())
                            {
                                self.queue_source.cancel();
                                self.error = Some(error);
                            }
                            if self.catalog_requests.playlist_choices_error.is_some() {
                                self.refresh_playlist_choices(cx);
                            }
                            self.refresh_remote(cx);
                            self.finish_account_playback(pending, true, cx);
                            if self.active_id.is_some()
                                && self.watch_pending.is_none()
                                && self.now_playing.is_none()
                                && let Some(track) = self.library.queue.current().cloned()
                            {
                                self.playback_request(
                                    PlaybackQuery::Watch {
                                        track: Box::new(track),
                                        mode: WatchMode::Details,
                                    },
                                    cx,
                                );
                            }
                            self.publish_desktop();
                            cx.notify();
                            return;
                        }
                        let installation =
                            connection
                                .session
                                .playback_credentials()
                                .and_then(|credentials| {
                                    self.player
                                        .as_ref()
                                        .ok_or_else(|| {
                                            anyhow::anyhow!(
                                                "The audio player is unavailable. Restart the app."
                                            )
                                        })?
                                        .set_credentials(credentials)
                                });
                        let response = match installation {
                            Ok(response) => response,
                            Err(error) => {
                                self.catalog_requests.discard_restore();
                                if self.active_id.is_none() {
                                    self.playback = Playback::Stopped;
                                }
                                self.account_operation = if renewing {
                                    Some(AccountOperation::RefreshFailed { resume: pending })
                                } else {
                                    restoring.then_some(AccountOperation::RestoreFailed)
                                };
                                self.notice = None;
                                self.report_connection(
                                    retry_change,
                                    Some(format!(
                                        "Could not activate playback credentials: {error:#}"
                                    )),
                                );
                                self.resume_browsing(cx);
                                self.publish_desktop();
                                cx.notify();
                                return;
                            }
                        };
                        let held = if restoring {
                            self.hold_pending_playback(true)
                        } else {
                            pending
                        };
                        let resume = held.or_else(|| {
                            if (renewing || restoring)
                                && self.active_id.is_some()
                                && self.playback != Playback::Stopped
                            {
                                self.library.queue.current().map(|track| {
                                    PlaybackIntent::Track(PlaybackResume {
                                        video_id: track.id.clone(),
                                        position: Some(self.playback_position()),
                                        paused: self.playback.is_paused(),
                                        mode: WatchMode::Details,
                                        watch: track.details.watch.clone(),
                                        record_history: restoring,
                                        advance: None,
                                    })
                                })
                            } else {
                                None
                            }
                        });
                        self.playback = resume
                            .as_ref()
                            .map_or(Playback::Stopped, PlaybackIntent::waiting_playback);
                        self.account_operation = Some(AccountOperation::Activating {
                            operation: operation.clone(),
                            resume,
                        });
                        self.notice = Some("Preparing account playback…".into());
                        self.cancel_playback_lookup();
                        self.reset_radio();
                        self.pending_advance = None;
                        if self.active_id.is_some() && self.playback == Playback::Stopped {
                            self.keep_stopped_position();
                        }
                        self.retire_stream();
                        cx.spawn(async move |view, cx| {
                            let result = response.recv().await.unwrap_or_else(|_| Err("The player stopped before confirming the account. Restart the app.".into()));
                            let _ = Self::update_with_window(&view, cx, |view, window, cx| {
                                if !matches!(&view.account_operation, Some(AccountOperation::Activating { operation: active, .. }) if active.matches(&operation)) { return; }
                                let Some(AccountOperation::Activating { resume, .. }) = view.account_operation.take() else { return; };
                                view.notice = None;
                                let previous_session = view.account.as_ref().map(|account| account.session.clone());
                                match connection.activate(&view.session, &operation, result) {
                                    Ok(connection) => {
                                        let session = connection.session.clone();
                                        let label = format!("Connected as {}", connection.account.name);
                                        view.account = Some(connection);
                                        if renewing {
                                            if previous_session
                                                .as_ref()
                                                .is_some_and(|prev| prev.resume_scope() != session.resume_scope())
                                            {
                                                view.disk_page_cache.wipe();
                                                view.sync.confirmed_edits.clear();
                                            }
                                            view.library_changed();
                                            // Read continuations belong to the exact session snapshot.
                                            view.page_cache.clear();
                                            view.forward_page = None;
                                            // Discard in-flight reads from the old session. Keep loaded
                                            // continuations only for this verified account.
                                            for target in CatalogTarget::ALL { view.catalog_requests.cancel(target); }
                                            // A link followed meanwhile waited on the page read just cancelled.
                                            let opening = match view.pending_navigation.take() {
                                                Some(PendingNavigation::Opening(route)) => Some(route),
                                                _ => None,
                                            };
                                            view.sync.cancel_playlist_refreshes();
                                            if let Some(expected) = &previous_session {
                                                view.renew_read_continuations(expected, &session);
                                                if let Err(error) = view.queue_source.renew_session(expected, session.clone()) {
                                                    view.queue_source.cancel();
                                                    view.error = Some(error);
                                                }
                                            }
                                            view.track_state.cancel();
                                            view.track_state_pending = None;
                                            view.song_text.cancel();
                                            if previous_session
                                                .as_ref()
                                                .is_some_and(|prev| prev.resume_scope() == session.resume_scope())
                                            {
                                                view.player_page.renew_account(&session, cx);
                                            } else {
                                                view.player_page.reset_account();
                                            }
                                            view.now_playing = None;
                                            view.media_pair = None;
                                            view.age_restricted = None;
                                            for (id, edit) in std::mem::take(&mut view.sync.rating_edits) {
                                                if let RatingEdit::Pending(rating) = edit { view.set_rating(&id, rating); }
                                            }
                                            view.sync.page_changes.clear();
                                            view.ratings.clear();
                                            view.pending_mutations.clear();
                                            view.clear_suggestions();
                                            view.library.queue.clear_account_state();
                                            match view.overlay_kind_mut() {
                                                Some(Overlay::PlaylistPicker { tracks }) => {
                                                    crate::library::clear_track_accounts(tracks);
                                                    view.refresh_playlist_choices(cx);
                                                }
                                                Some(Overlay::Track { .. } | Overlay::SongText { .. } | Overlay::CommentSort) => view.drop_overlay(cx),
                                                _ => {}
                                            }
                                            view.search.update(cx, |search, cx| search.renew_session(previous_session.as_ref(), session.clone(), window, cx));
                                            if let Some(route) = opening { view.navigate(route, cx); }
                                            view.error = None;
                                            view.refresh_remote(cx);
                                        } else {
                                            let scope = CacheScope::for_session(&session);
                                            if previous_session
                                                .as_ref()
                                                .is_some_and(|prev| prev.resume_scope() != session.resume_scope())
                                            {
                                                view.disk_page_cache.wipe();
                                            } else {
                                                view.disk_page_cache.ensure_scope(&scope);
                                            }
                                            view.clear_account_state(cx);
                                            if let Some(window) = window { window.focus(&view.focus, cx); }
                                            view.open_account_home(cx);
                                            view.hydrate_startup_sidebar(&session);
                                            view.request(Query::SidebarPlaylists, cx);
                                            view.notice = (!restoring).then_some(label);
                                            view.refresh_current_account(cx);
                                        }
                                        view.finish_account_playback(resume, renewing, cx);
                                        view.load_current_details(cx);
                                        if retry_change { view.report_connection(retry_change, None); }
                                        if save_session && view.account_commands.try_send(account::Command::Persist(session)).is_err() {
                                            view.error = Some("Connected for this session, but the account could not be queued for keyring storage.".into());
                                        }
                                    }
                                    Err(error) => {
                                        view.catalog_requests.discard_restore();
                                        view.account_operation = if renewing { Some(AccountOperation::RefreshFailed { resume }) }
                                            else { restoring.then_some(AccountOperation::RestoreFailed) };
                                        view.playback = Playback::Stopped;
                                        view.report_connection(retry_change, Some(format!("Could not activate the account: {error:#}")));
                                    }
                                }
                                view.resume_browsing(cx);
                                view.publish_desktop();
                                cx.notify();
                            });
                        }).detach();
                    }
                    Ok(None) => {
                        self.account_operation = None;
                        self.notice = None;
                    }
                    Err(error) => {
                        if renewing && self.active_id.is_none() {
                            self.playback = Playback::Stopped;
                        }
                        self.account_operation = if renewing {
                            Some(AccountOperation::RefreshFailed { resume: pending })
                        } else {
                            restoring.then_some(AccountOperation::RestoreFailed)
                        };
                        self.notice = None;
                        self.report_connection(retry_change, Some(error));
                    }
                }
            }
            account::Event::Applied {
                session,
                mutation,
                result,
                session_rejected,
            } => {
                if !self
                    .account
                    .as_ref()
                    .is_some_and(|connection| Arc::ptr_eq(&connection.session, &session))
                {
                    return;
                }
                if session_rejected {
                    self.refresh_session(true, cx);
                }
                // Comments change nothing outside their list, so cached pages stay usable.
                match *mutation {
                    Mutation::VoteComment { .. } => {
                        return self.comment_vote_applied(*mutation, result, cx);
                    }
                    Mutation::PostComment { .. } => {
                        return self.comment_post_applied(*mutation, result, window, cx);
                    }
                    _ => {}
                }
                self.library_changed();
                let mut mutation = *mutation;
                let key = mutation.key();
                let mut waiting = self.pending_mutations.remove(&key).unwrap_or_default();
                let edits_details = |edit: &Mutation| matches!(edit, Mutation::EditPlaylist { .. });
                if edits_details(&mutation) && !waiting.iter().any(edits_details) {
                    self.sync.unconfirmed_details.remove(&key);
                }
                // Until the reply the bookmark still offers the same action. A
                // rejected edit should wait for a new click before retrying.
                if let Mutation::CollectionLibrary { save, .. } = &mutation {
                    while let Some(Mutation::CollectionLibrary { save: next, .. }) = waiting.front()
                        && next == save
                    {
                        waiting.pop_front();
                    }
                }
                // A newer rating still to send would take the failed one on screen for the
                // one to go back to, should it fail as well.
                let superseded =
                    result.is_err() && waiting.iter().any(|next| requested_rating(next).is_some());
                if matches!(mutation, Mutation::RateSong { .. }) && !superseded {
                    self.finish_rating(&key, result.is_err());
                }
                match result {
                    Ok(effect) => {
                        if let Mutation::SongLibrary { track, save } = &mutation {
                            if let Some(pending) = &mut self.watch_pending {
                                pending.confirm_library_edit(track, *save);
                            }
                            if let Some(pending) = &mut self.track_state_pending {
                                pending.confirm_library_edit(track, *save);
                            }
                        }
                        acknowledge_song_change(
                            &mut self.library.queue,
                            &mut self.ratings,
                            &mutation,
                        );
                        match &mutation {
                            // An artist's Subscribed button is its own confirmation.
                            Mutation::CollectionLibrary { collection, .. }
                                if collection.id.starts_with("UC") => {}
                            Mutation::SongLibrary { save, .. }
                            | Mutation::CollectionLibrary { save, .. } => {
                                self.show_library_toast(*save, cx)
                            }
                            _ => {}
                        }
                        if let Effect::EditedPlaylist(page) = &effect
                            && let Mutation::EditPlaylist {
                                id, description, ..
                            } = &mut mutation
                        {
                            // The links are ranges of the description as YouTube saved it.
                            description.clone_from(&page.description);
                            self.patch_edited_header(sync::EditedHeader::new(id, page));
                        }
                        let dismissed = match &mutation {
                            Mutation::DismissCard { dismissal } => {
                                Some((dismissal.clone(), self.home_card(dismissal)))
                            }
                            _ => None,
                        };
                        if !matches!(mutation, Mutation::AddToPlaylist { .. }) {
                            self.patch_confirmed(&mutation, cx);
                        }
                        if let Some((dismissal, card)) = dismissed {
                            self.show_dismissal_toast(dismissal, card, cx);
                        }
                        if let Mutation::RestoreCard { undo, .. } = &mutation
                            && let Some(confirmation) = undo.confirmation.clone()
                        {
                            self.show_toast(confirmation, cx);
                        }
                        if let Mutation::RemoveSearchHistory { token } = &mutation {
                            self.search.update(cx, |search, cx| {
                                search.settle_history_removal(token, true, cx)
                            });
                        }
                        match effect {
                            Effect::CreatedPlaylist { id, page } => {
                                self.disk_page_cache
                                    .invalidate(CacheKey::Library(Section::Landing));
                                self.disk_page_cache
                                    .invalidate(CacheKey::Library(Section::Playlists));
                                self.disk_page_cache.invalidate(CacheKey::Sidebar);
                                self.record_recent_playlist(&id);
                                self.request(
                                    Query::Revalidate(Box::new(Query::SidebarPlaylists)),
                                    cx,
                                );
                                if self.going_elsewhere(cx) {
                                    self.show_toast("Playlist created", cx);
                                } else if self.overlay.is_none()
                                    && let Mutation::CreatePlaylist { title, .. } = &mutation
                                {
                                    let route = Route::Browse(BrowseLink::new(
                                        format!("VL{id}"),
                                        title.trim(),
                                    ));
                                    self.navigate_with_page(route, page.map(|page| *page), cx);
                                }
                            }
                            Effect::CommentPosted(_) | Effect::EditedPlaylist(_) => {}
                            Effect::AlreadyAdded => {
                                if let Mutation::AddToPlaylist { id, tracks, .. } = mutation {
                                    self.show_action_toast(
                                        already_added_text(tracks.len()),
                                        ToastAction::AddDuplicate { id, tracks },
                                        cx,
                                    );
                                }
                            }
                            Effect::PlaylistAdded { additions, toast } => {
                                if let Mutation::AddToPlaylist { id, .. } = &mutation {
                                    self.record_recent_playlist(id);
                                    self.acknowledge_suggestions(id, &additions, cx);
                                    self.patch_added(id, additions, cx);
                                    self.sync_disk_cache_after_mutation(&mutation);
                                    // YouTube's own confirmation, else the web's wording for it.
                                    let toast = toast.or_else(|| {
                                        self.sidebar_playlists
                                            .iter()
                                            .find(|playlist| {
                                                playlist.id.trim_start_matches("VL")
                                                    == id.trim_start_matches("VL")
                                            })
                                            .map(|playlist| format!("Saved to {}", playlist.title))
                                    });
                                    self.show_toast(
                                        toast.unwrap_or_else(|| "Saved to playlist".into()),
                                        cx,
                                    );
                                }
                            }
                            Effect::EpisodeForLater { toast } => {
                                if let Mutation::EpisodeForLater { save, .. } = &mutation {
                                    self.show_toast(
                                        toast.unwrap_or_else(|| {
                                            if *save {
                                                "Saved to Episodes for Later"
                                            } else {
                                                "Removed from Episodes for Later"
                                            }
                                            .into()
                                        }),
                                        cx,
                                    );
                                }
                            }
                            Effect::Changed => {
                                match &mutation {
                                    Mutation::RemoveFromPlaylist { id, entries } => {
                                        self.refresh_playlist_metadata(
                                            id,
                                            Vec::new(),
                                            entries
                                                .iter()
                                                .map(|entry| entry.set_video_id.clone())
                                                .collect(),
                                            None,
                                            cx,
                                        );
                                    }
                                    Mutation::MoveInPlaylist {
                                        id, set_video_id, ..
                                    } => {
                                        self.refresh_playlist_metadata(
                                            id,
                                            Vec::new(),
                                            Vec::new(),
                                            Some(set_video_id),
                                            cx,
                                        );
                                    }
                                    _ => {}
                                }
                                if let Mutation::DeletePlaylist { id } = &mutation {
                                    // Only the deleted playlist's own page gives way to Playlists.
                                    let showing = sync::matches_playlist(&self.route, id);
                                    let id = id.trim_start_matches("VL");
                                    self.recent_playlists.retain(|entry| entry != id);
                                    self.recent_save_ids.retain(|entry| entry != id);
                                    self.request(
                                        Query::Revalidate(Box::new(Query::SidebarPlaylists)),
                                        cx,
                                    );
                                    if showing && !self.going_elsewhere(cx) {
                                        self.navigate(Route::Library(Section::Playlists), cx);
                                    }
                                }
                            }
                        }
                    }
                    Err(error) => match mutation {
                        Mutation::RemoveSearchHistory { token } => {
                            self.search_history_kept(&token, cx)
                        }
                        // Keep the button under the pointer for a retry.
                        Mutation::RateSong { .. } | Mutation::CollectionLibrary { .. }
                            if !session_rejected =>
                        {
                            self.show_edit_error(key.clone(), error, cx);
                        }
                        _ => self.error = Some(error),
                    },
                }
                if let Some(next) = waiting.pop_front() {
                    if !session_rejected && self.mutate(next, cx) {
                        if let Some((rating, previous)) = waiting.iter().find_map(requested_rating)
                        {
                            self.preview_rating(&key, rating, previous);
                        }
                        self.pending_mutations.insert(key, waiting);
                    } else {
                        self.finish_rating(&key, true);
                        self.sync.unconfirmed_details.remove(&key);
                    }
                }
            }
            account::Event::Persisted {
                session,
                result,
                keyring_unavailable,
            } => {
                if !self
                    .account
                    .as_ref()
                    .is_some_and(|connection| Arc::ptr_eq(&connection.session, &session))
                {
                    return;
                }
                if keyring_unavailable {
                    self.show_overlay(Overlay::NoKeyring(session), window, cx);
                } else if let Err(error) = result {
                    self.error = Some(format!(
                        "Connected for this session, but the account was not saved: {error}"
                    ));
                }
            }
            account::Event::PlaybackReported {
                session,
                video_id,
                result,
                session_rejected,
                watchtime,
                resume_seconds,
            } => {
                if !self
                    .account
                    .as_ref()
                    .is_some_and(|connection| Arc::ptr_eq(&connection.session, &session))
                {
                    return;
                }
                if !watchtime {
                    self.listening
                        .playback_start_reported(&session, &video_id, result.is_ok());
                }
                if result.is_ok()
                    && let Some(seconds) = resume_seconds
                    && self
                        .library
                        .queue
                        .current()
                        .is_some_and(|track| track.id == video_id)
                    && let Some(index) = self.library.queue.index
                {
                    self.library.queue.track_mut(index).details.resume_seconds = Some(seconds);
                    self.resume_account_position(cx);
                }
                if session_rejected {
                    self.refresh_session(false, cx);
                }
                match result {
                    Ok(()) => {
                        self.history_generation = self.history_generation.wrapping_add(1);
                        if !watchtime
                            && self.overlay.is_none()
                            && !self.catalog_requests.is_loading(CatalogTarget::Page)
                            && matches!(
                                self.route,
                                Route::Recent | Route::Library(Section::History)
                            )
                        {
                            self.revalidate_page(cx);
                        }
                    }
                    Err(error) => {
                        let title = self
                            .library
                            .queue
                            .tracks
                            .iter()
                            .find(|track| track.id == video_id)
                            .map_or("this song", |track| track.title.as_str());
                        self.error = Some(format!(
                            "Could not save {title} to YouTube Music history: {error}"
                        ));
                    }
                }
            }
        }
        self.resume_browsing(cx);
        self.publish_desktop();
        cx.notify();
    }
}

pub(in crate::app) fn apply_track_details(
    queue: &mut Queue,
    ratings: &mut HashMap<String, Rating>,
    source: &Track,
    fresh: bool,
) {
    let mut matched = false;
    for index in 0..queue.tracks.len() {
        let track = &queue.tracks[index];
        if track.id != source.id {
            continue;
        }
        matched = true;
        let mut details = source.details.clone();
        details.set_video_id = track.details.set_video_id.clone();
        details.playlist_row = track.details.playlist_row.clone();
        details.credits_id = details
            .credits_id
            .or_else(|| track.details.credits_id.clone());
        if !fresh {
            details.rating = track.details.rating;
            details.set_library_from(&track.details, track.details.in_library);
            details.remove_history = track.details.remove_history.clone();
            if let (Some(dest), Some(src)) = (&mut details.episode, &track.details.episode) {
                dest.saved_for_later = src.saved_for_later;
            }
        }
        details.watch = track.details.watch.clone().or(details.watch);
        details.pair = details.pair.or_else(|| track.details.pair.clone());
        details.video |= track.details.video;
        // A song's own reply leaves out the explicit badge its album or playlist row shows.
        details.explicit |= track.details.explicit;
        // Keep the saved labels paired with their issued credit, including reordered artists.
        let update_artist = details.episode.is_some()
            || details
                .credits
                .as_ref()
                .is_some_and(|c| c.has_artist_link());
        let duration = track.duration.or(source.duration);
        if track.details == details
            && track.duration == duration
            && (!update_artist || track.artist == source.artist)
            && (source.album.is_none() || track.album == source.album)
        {
            continue;
        }
        let track = queue.track_mut(index);
        track.details = details;
        track.duration = duration;
        if update_artist {
            track.artist.clone_from(&source.artist);
        }
        if source.album.is_some() {
            track.album.clone_from(&source.album);
        }
    }
    if matched && fresh {
        if let Some(rating) = source.details.rating {
            ratings.insert(source.id.clone(), rating);
        } else {
            ratings.remove(&source.id);
        }
    }
}

pub(in crate::app) fn acknowledge_song_change(
    queue: &mut Queue,
    ratings: &mut HashMap<String, Rating>,
    mutation: &Mutation,
) {
    match mutation {
        Mutation::RateSong { track, rating } => {
            ratings.insert(track.id.clone(), *rating);
            queue.update_tracks(
                |current| current.id == track.id && current.details.rating != Some(*rating),
                |current| current.details.rating = Some(*rating),
            );
        }
        Mutation::SongLibrary { track, save } => {
            queue.update_tracks(
                |current| {
                    current.id == track.id
                        && (current.details.in_library != Some(*save)
                            || current.details.add_library != track.details.add_library
                            || current.details.remove_library != track.details.remove_library
                            || (track.details.episode.is_some()
                                && current
                                    .details
                                    .episode
                                    .as_ref()
                                    .is_some_and(|ep| ep.saved_for_later != Some(*save))))
                },
                |current| {
                    current
                        .details
                        .set_library_from(&track.details, Some(*save));
                    if track.details.episode.is_some()
                        && let Some(ep) = &mut current.details.episode
                    {
                        ep.saved_for_later = Some(*save);
                    }
                },
            );
        }
        Mutation::EpisodeForLater { track, save } => {
            queue.update_tracks(
                |current| {
                    current.id == track.id
                        && current
                            .details
                            .episode
                            .as_ref()
                            .is_some_and(|ep| ep.saved_for_later != Some(*save))
                },
                |current| {
                    if let Some(ep) = &mut current.details.episode {
                        ep.saved_for_later = Some(*save);
                    }
                },
            );
        }
        _ => {}
    }
}
