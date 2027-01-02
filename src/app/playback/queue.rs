//! Watch workers, queue changes, autoplay, and track advancement.

use super::super::*;
use super::transport::{PREVIOUS_RESTART_SECONDS, skip_playback};
use crate::app::read_ahead;
use crate::library::RadioShuffle;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

fn prefetch_queue_source(
    queue: &mut Queue,
    source: &mut queue_source::Worker,
    ratings: &HashMap<String, Rating>,
    session: Option<&Arc<Session>>,
) -> Result<(), String> {
    // Request another page when at most three playable songs remain.
    let start = queue.index.map_or(0, |index| index + 1);
    if !queue.incomplete
        || queue
            .tracks
            .iter()
            .skip(start)
            .filter(|track| !is_disliked(ratings, track))
            .nth(3)
            .is_some()
    {
        return Ok(());
    }
    source.restore(queue, session);
    let retry = source.retryable_failure();
    source.load(session, retry).map(|_| ())
}

impl Music {
    fn take_queue_advance(&mut self) -> Option<QueueAdvance> {
        match self.pending_advance {
            Some(PendingAdvance::Queue { intent, .. }) => {
                self.pending_advance = None;
                Some(intent)
            }
            _ => None,
        }
    }

    fn take_autoplay_advance(&mut self) -> Option<QueueAdvance> {
        match self.pending_advance {
            Some(PendingAdvance::Autoplay(intent)) => {
                self.pending_advance = None;
                Some(intent)
            }
            _ => None,
        }
    }

    pub(in crate::app) fn start_queue(&mut self, query: PlaybackQuery, cx: &mut Context<Self>) {
        if self.library.queue.current().is_some() {
            self.player_open = true;
            self.open_player_on_queue = false;
        } else {
            self.open_player_on_queue = true;
        }
        self.start_queue_with_pause(query, false, cx);
    }

    /// Starts fetching the queue that a click on the pressed button starts, and its first
    /// song's stream when YouTube Music already names that song.
    pub(in crate::app) fn press_queue(&self, query: &PlaybackQuery) {
        let first = self.playback_jobs.press(self.queue_job(query.clone()));
        if let Some(first) = query.first_song().or(first.as_deref()) {
            self.press_song(first);
        }
    }

    pub(in crate::app) fn queue_job(&self, query: PlaybackQuery) -> PlaybackJob {
        PlaybackJob {
            id: 0,
            account_revision: self.account_revision,
            query,
            session: self.account.as_ref().map(|account| account.session.clone()),
        }
    }

    pub(in crate::app) fn start_queue_with_pause(
        &mut self,
        query: PlaybackQuery,
        paused: bool,
        cx: &mut Context<Self>,
    ) {
        self.drop_song_link();
        self.dismiss_order_toast(cx);
        self.library.queue.additions = None;
        let loading = Playback::loading(paused);
        if let Some(resume) = self
            .account_operation
            .as_mut()
            .and_then(AccountOperation::pending_playback)
        {
            *resume = Some(PlaybackIntent::Queue {
                query,
                paused,
                advance: None,
            });
            self.playback = loading;
            self.notice = Some("Loading music…".into());
            self.stop_stream();
            self.cancel_playback_lookup();
            self.finish_deferred_playback_input(cx);
            return;
        }

        self.finish_listening(false);
        self.reset_radio();
        self.stop_stream();
        self.position = 0.;
        self.playback = loading;
        self.now_playing = None;
        self.media_pair = None;
        self.queue_source.cancel();
        self.pending_advance = None;
        self.notice = Some("Loading music…".into());
        if let Some(first) = query.first_song() {
            self.press_song(first);
        }
        self.playback_request(query, cx);
    }

    /// The queue that was to replace this song never came, so Play goes on from where it was.
    fn stop_at_replaced_song(&mut self) {
        self.playback = Playback::Stopped;
        self.listening.restored = self.library.last_position.clone();
        self.position = self
            .listening
            .restored_position(self.library.queue.current())
            .unwrap_or(0.);
    }

    pub(in crate::app) fn playback_request(
        &mut self,
        query: PlaybackQuery,
        cx: &mut Context<Self>,
    ) {
        let is_more = matches!(query, PlaybackQuery::More(_));
        let id = if is_more {
            if !self.playback_jobs.is_empty() || self.radio_request.is_some() {
                return;
            }
            let id = self.radio_generation.fetch_add(1, Ordering::Relaxed) + 1;
            self.radio_request = Some(RadioRequest::More(id));
            id
        } else {
            self.discard_pending_playback();
            self.discard_pending_watch();
            self.watch_pending = Some(PendingSongRead::new(query.clone()));
            self.playback_generation.fetch_add(1, Ordering::Relaxed) + 1
        };
        let session = self
            .account
            .as_ref()
            .map(|connection| connection.session.clone());
        if !self.playback_jobs.submit(PlaybackJob {
            id,
            account_revision: self.account_revision,
            query,
            session,
        }) {
            if is_more {
                if self.radio_request == Some(RadioRequest::More(id)) {
                    self.radio_request = None;
                }
            } else {
                self.discard_pending_watch();
                self.open_player_on_queue = false;
                if self.library.queue.current().is_none() {
                    self.close_player_page();
                }
            }
            self.take_autoplay_advance();
            if self.active_id.is_none() {
                self.playback = Playback::Stopped;
                self.notice = None;
            }
            self.error = Some(
                "The playback details connection stopped. Restart the app to reconnect.".into(),
            );
        }
        self.notify_playback(cx);
    }

    pub(in crate::app) fn discard_pending_watch(&mut self) -> Option<PlaybackQuery> {
        let request = self.watch_pending.take()?.request;
        if request.replaces_queue() {
            self.library.queue.additions = None;
        }
        Some(request)
    }

    pub(in crate::app) fn cancel_playback_lookup(&mut self) {
        self.playback_generation.fetch_add(1, Ordering::Relaxed);
        self.discard_pending_watch();
        self.drop_song_link();
        self.discard_pending_playback();
    }

    pub(in crate::app) fn discard_pending_playback(&mut self) {
        if let Some(PlaybackJob {
            id,
            query: PlaybackQuery::More(_),
            ..
        }) = self.playback_jobs.discard_pending()
            && self.radio_request == Some(RadioRequest::More(id))
        {
            self.radio_request = None;
        }
    }

    pub(in crate::app) fn reset_radio(&mut self) {
        self.radio_generation.fetch_add(1, Ordering::Relaxed);
        self.radio = None;
        if self.filtering_queue() {
            self.library.queue.additions = None;
        }
        self.radio_request = None;
        self.autoplay_seeded = false;
        self.autoplay_playlist_asked = false;
        self.take_autoplay_advance();
        self.autoplay_tracks.clear();
        self.autoplay_chips.clear();
    }

    pub(in crate::app) fn extend_autoplay(&mut self, cx: &mut Context<Self>) {
        if !self.library.music_autoplay() {
            return;
        }
        if self.autoplay_tracks.len() > 3 {
            return;
        }
        let Some(index) = self.library.queue.index else {
            return;
        };
        // The web lists what follows an album or playlist as soon as it plays.
        if !self.autoplay_playlist_asked
            && self.radio.is_none()
            && let Some(playlist) = &self.library.queue.playlist
        {
            let session = self.account.as_ref().map(|account| account.session.clone());
            self.radio = Some(WatchContinuation::after_playlist(playlist, session));
            self.autoplay_playlist_asked = true;
        }
        let starts_mix = self
            .radio
            .as_ref()
            .is_some_and(WatchContinuation::starts_mix);
        // Once Next or a track end has exhausted the playable queue, even a
        // long tail of disliked rows needs its first recommendation now.
        if !starts_mix
            && !self
                .pending_advance
                .is_some_and(PendingAdvance::is_autoplay)
            && self.library.queue.tracks.len().saturating_sub(index + 1) > 3
        {
            return;
        }
        if let Some(continuation) = self.radio.clone() {
            self.playback_request(PlaybackQuery::More(continuation), cx);
            return;
        }
        if self.autoplay_seeded {
            return;
        }
        let Some(watch) = &self.now_playing else {
            // The song's details never arrived, so what to play after it is still unknown.
            if self
                .pending_advance
                .is_some_and(PendingAdvance::is_autoplay)
                && self.watch_pending.is_none()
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
            return;
        };
        if !watch.current.as_ref().is_some_and(|track| {
            self.library
                .queue
                .current()
                .is_some_and(|current| current.id == track.id)
        }) {
            return;
        }
        self.autoplay_seeded = true;
        self.autoplay_chips = watch.chips.clone();
        if let Some(current) = watch.current_index {
            append_recommendations(
                &self.library.queue,
                &mut self.autoplay_tracks,
                watch.queue.iter().skip(current + 1).cloned(),
            );
            self.radio = watch.continuation.clone();
        }
    }

    fn advance_with_autoplay(&mut self, natural: bool) -> bool {
        let layout = self.up_next_layout();
        let autoplay = self.library.music_autoplay();
        let advanced = self.library.queue.advance_with_autoplay(
            self.library.repeat,
            natural,
            autoplay,
            &mut self.autoplay_tracks,
            |track| is_disliked(&self.ratings, track),
        );
        if advanced {
            self.follow_autoplay_focus(layout);
        }
        advanced
    }

    pub(in crate::app) fn resume_autoplay(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(PendingAdvance::Autoplay(intent)) = self.pending_advance else {
            return false;
        };
        if self.advance_with_autoplay(intent.natural) {
            self.pending_advance = None;
            self.follow_queue_selection(intent.playback, cx);
            return true;
        }
        // A page of only disliked recommendations moves on to the next page.
        if self.radio_request.is_none() && self.watch_pending.is_none() && self.radio.is_some() {
            self.extend_autoplay(cx);
        }
        if self.radio_request.is_some() || self.watch_pending.is_some() {
            self.playback = intent.waiting_playback();
        } else {
            self.pending_advance = None;
            self.playback = Playback::Stopped;
        }
        false
    }

    pub(in crate::app) fn playback_result(
        &mut self,
        result: PlaybackResult,
        cx: &mut Context<Self>,
    ) {
        match result {
            PlaybackResult::Watch {
                id,
                account_revision,
                update,
                mut collection,
                result,
                session_rejected,
            } => {
                if id != self.playback_generation.load(Ordering::Relaxed) {
                    return;
                }
                if session_rejected && account_revision == self.account_revision {
                    self.refresh_session(false, cx);
                    if matches!(
                        self.account_operation,
                        Some(AccountOperation::Refreshing { .. })
                    ) {
                        self.discard_pending_watch();
                        self.notify_playback(cx);
                        return;
                    }
                }
                let pending = self.watch_pending.take();
                let additions = if update == QueueUpdate::Replace {
                    self.library.queue.additions.take()
                } else {
                    None
                };
                let advance = if update != QueueUpdate::Preserve {
                    self.take_queue_advance()
                } else {
                    None
                };
                match result {
                    Ok(watch) => {
                        let mut watch = *watch;
                        let fresh = account_revision == self.account_revision;
                        for track in watch.current.iter_mut().chain(&mut watch.queue) {
                            if !fresh {
                                track.details.clear_account_state();
                            } else {
                                if let Some(pending) = &pending {
                                    pending.replay_library_edit(track);
                                }
                                if self.sync.rating_edits.contains_key(&track.id)
                                    || pending
                                        .as_ref()
                                        .is_some_and(|pending| pending.protects_rating(&track.id))
                                {
                                    track.details.rating = self.ratings.get(&track.id).copied();
                                }
                            }
                        }
                        if let Some(issued) = &mut watch.current
                            && let Some(queued) = self
                                .library
                                .queue
                                .current()
                                .filter(|queued| queued.id == issued.id)
                        {
                            retain_artist_links(issued, queued);
                        }
                        let replaced =
                            match adopt_watch_queue(&mut self.library.queue, &watch, update) {
                                Ok(replaced) => replaced,
                                Err(error) => {
                                    if update == QueueUpdate::Replace || self.active_id.is_none() {
                                        self.stop_at_replaced_song();
                                    }
                                    self.open_player_on_queue = false;
                                    if self.library.queue.current().is_none() {
                                        self.close_player_page();
                                    }
                                    self.notice = None;
                                    self.error = Some(error);
                                    self.notify_playback(cx);
                                    return;
                                }
                            };
                        if replaced {
                            self.cancel_queue_drag();
                            self.dismiss_order_toast(cx);
                            if !fresh && let Some(collection) = &mut collection {
                                collection.clear_actions();
                            }
                            self.library.queue.collection = collection;
                            self.reset_radio();
                            let session =
                                self.account.as_ref().map(|account| account.session.clone());
                            self.queue_source.attach_watch(
                                &mut self.library.queue,
                                &watch,
                                session,
                            );
                            if let Some(additions) = additions {
                                additions.replay(&mut self.library.queue);
                            }
                            self.pending_advance = None;
                            self.autoplay_seeded = true;
                            self.notice = None;
                            if std::mem::take(&mut self.open_player_on_queue)
                                && self.library.queue.current().is_some()
                            {
                                self.player_open = true;
                            }
                        }
                        if fresh
                            && self.account.is_none()
                            && watch
                                .source_target
                                .as_ref()
                                .is_some_and(WatchTarget::is_generated)
                            && let Some(shuffle) = &watch.shuffle
                        {
                            if replaced {
                                self.library.queue.radio_shuffle =
                                    Some(RadioShuffle::Issued(shuffle.clone()));
                            } else if self.library.queue.radio_shuffle.is_none()
                                && matches!(
                                    self.library.queue.tracks.as_slice(),
                                    [only] if watch.current.as_ref().is_some_and(|track| track.id == only.id)
                                )
                            {
                                self.library.queue.radio_shuffle =
                                    Some(RadioShuffle::Autoplay(shuffle.shuffled));
                            }
                        }
                        if let Some(track) = &watch.current {
                            apply_track_details(
                                &mut self.library.queue,
                                &mut self.ratings,
                                track,
                                fresh,
                            );
                            if let Some(length) = track.duration {
                                self.fill_lengths(&HashMap::from([(track.id.clone(), length)]));
                            }
                        }
                        if self
                            .library
                            .queue
                            .current()
                            .is_some_and(|track| track.details.episode.is_some())
                        {
                            if self
                                .pending_advance
                                .is_some_and(PendingAdvance::is_autoplay)
                            {
                                self.playback = Playback::Stopped;
                            }
                            self.reset_radio();
                        }
                        self.overlay_ratings();
                        // Save the mix name when watch details arrive after the queue was saved.
                        if let [only] = self.library.queue.tracks.as_slice()
                            && self.library.queue.playing_from.is_none()
                            && watch
                                .current
                                .as_ref()
                                .is_some_and(|issued| issued.id == only.id)
                            && let Some(source) = &watch.source
                        {
                            self.library.queue.playing_from = Some(source.clone());
                            self.save();
                        }
                        self.resume_account_position(cx);
                        let current = self.library.queue.current();
                        if watch
                            .current
                            .as_ref()
                            .zip(current)
                            .is_some_and(|(issued, current)| issued.id == current.id)
                            && let Some(pair) = watch
                                .alternatives
                                .as_deref()
                                .or(current.and_then(|track| track.details.pair.as_deref()))
                        {
                            let mut pair = Box::new(pair.clone());
                            pair.song.details.clear_account_state();
                            pair.video.details.clear_account_state();
                            self.media_pair = Some(pair);
                        }
                        let switch_mode = (update == QueueUpdate::Replace
                            || self.active_id.is_some())
                            && current.is_some_and(|current| {
                                self.media_pair
                                    .as_ref()
                                    .and_then(|pair| pair.target(&current.id, self.library.video))
                                    .is_some_and(|target| target.id != current.id)
                            });
                        if update == QueueUpdate::Preserve && self.autoplay_tracks.is_empty() {
                            self.autoplay_seeded = false;
                        }
                        self.now_playing = Some(watch);
                        let player_open = self.player_open;
                        match post_watch_action(update, advance, switch_mode) {
                            PostWatchAction::Advance(intent) => {
                                self.advance_queue(intent, cx);
                            }
                            PostWatchAction::ReplaceAndPlay { swap_media } => {
                                let paused = self.playback.is_paused();
                                self.listening.restored = None;
                                if swap_media {
                                    self.video_error = None;
                                    self.switch_current_media_alternative();
                                }
                                self.play_current_resuming(paused, WatchMode::Details, cx);
                            }
                            PostWatchAction::SwitchMedia => {
                                self.set_video_mode(self.library.video, cx);
                            }
                            PostWatchAction::Idle => {
                                self.extend_autoplay(cx);
                                self.resume_autoplay(cx);
                                if replaced {
                                    self.prefetch_queue(cx);
                                    self.save();
                                }
                            }
                        }
                        self.player_open = player_open;
                    }
                    Err(error)
                        if update != QueueUpdate::Preserve
                            && (update == QueueUpdate::Replace || self.active_id.is_none()) =>
                    {
                        self.stop_at_replaced_song();
                        self.open_player_on_queue = false;
                        if self.library.queue.current().is_none() {
                            self.close_player_page();
                        }
                        self.notice = None;
                        self.error = Some(error);
                    }
                    Err(error) if update == QueueUpdate::Adopt => {
                        // Apply a Song/Video switch made while the playlist loaded.
                        self.set_video_preference(self.library.video, cx);
                        self.notice = Some(format!(
                            "Could not load the playlist. Playing the selected song: {error}"
                        ));
                    }
                    Err(error) => {
                        let waited = self.take_autoplay_advance().is_some();
                        if waited {
                            self.playback = Playback::Stopped;
                        }
                        // Details for a song waiting for Play load again when it starts.
                        if waited || self.active_id.is_some() {
                            self.notice = Some(format!(
                                "{}{}",
                                pages::DETAILS_UNAVAILABLE,
                                pages::error_summary(&error)
                            ));
                        }
                    }
                }
            }
            PlaybackResult::More {
                id,
                result,
                session_rejected,
            } => {
                if id != self.radio_generation.load(Ordering::Relaxed) {
                    return;
                }
                if self.radio_request == Some(RadioRequest::More(id)) {
                    self.radio_request = None;
                }
                if session_rejected {
                    self.refresh_session(false, cx);
                    if matches!(
                        self.account_operation,
                        Some(AccountOperation::Refreshing { .. })
                    ) {
                        self.notify_playback(cx);
                        return;
                    }
                }
                match result {
                    Ok(page) => {
                        // Recommendations that leave nothing to play end the radio, so a run of
                        // unavailable rows cannot keep autoplay requesting more.
                        self.radio = page.continuation.filter(|_| !page.queue.is_empty());
                        if !page.chips.is_empty() {
                            self.autoplay_chips = page.chips;
                        }
                        append_recommendations(
                            &self.library.queue,
                            &mut self.autoplay_tracks,
                            page.queue,
                        );
                        if self
                            .pending_advance
                            .is_some_and(PendingAdvance::is_autoplay)
                            && self.autoplay_tracks.is_empty()
                        {
                            self.extend_autoplay(cx);
                        }
                        self.resume_autoplay(cx);
                    }
                    // The current song's own mix follows instead.
                    Err(_)
                        if self
                            .radio
                            .as_ref()
                            .is_some_and(WatchContinuation::starts_mix) =>
                    {
                        self.radio = None;
                        let needs_song_mix = std::mem::take(&mut self.autoplay_seeded);
                        if needs_song_mix {
                            if self.library.music_autoplay()
                                && self.watch_pending.is_none()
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
                        } else {
                            self.extend_autoplay(cx);
                            self.resume_autoplay(cx);
                        }
                    }
                    Err(error) => {
                        if self.take_autoplay_advance().is_some() {
                            self.playback = Playback::Stopped;
                        }
                        self.error = Some(format!("Could not load more music: {error}"));
                    }
                }
            }
        }
        self.notify_playback(cx);
    }

    pub(in crate::app) fn replace_page_queue(&mut self, selected: usize, cx: &mut Context<Self>) {
        self.cancel_queue_drag();
        self.dismiss_order_toast(cx);
        self.pending_advance = None;
        self.reset_radio();
        self.now_playing = None;
        let browse_id = self
            .route
            .collection_browse_id(self.account.is_some())
            .map(str::to_owned);
        if self.guest_likes() {
            self.queue_source.cancel();
            self.library
                .queue
                .replace_tracks(self.library.liked.playable(), selected);
            self.library.queue.playing_from = Some(self.page.title.clone());
        } else {
            let request = match (&self.route, browse_id.as_deref()) {
                (Route::Search(search), _) => PageRequest::Search(search.clone()),
                (Route::Library(section), None) => PageRequest::for_page(&section.link().id),
                (_, Some(id)) => PageRequest::for_page(id),
                _ => PageRequest::Browse,
            };
            let session = self.account.as_ref().map(|account| account.session.clone());
            self.queue_source.replace_queue(
                &mut self.library.queue,
                &self.page,
                selected,
                request,
                session,
            );
        }
        self.listening.restored = None;
        self.open_player_on_queue = false;
        self.player_open = self.library.queue.current().is_some();
        if let Some(id) = browse_id.as_deref() {
            let header = self.page.header.as_ref();
            self.library.queue.playlist = header
                .and_then(|header| {
                    header
                        .collection
                        .play
                        .as_ref()
                        .and_then(|play| play.playlist())
                        .or(header.collection.playlist_id.as_deref())
                })
                .map(str::to_owned);
            self.library.queue.collection = header
                .and_then(|header| {
                    queue_source::CollectionPlayback::new(
                        id,
                        &header.collection,
                        PlaybackOrder::Original,
                    )
                })
                .or_else(|| {
                    header
                        .is_none_or(|header| !header.collection.upcoming)
                        .then(|| queue_source::CollectionPlayback::from_page(id))
                        .flatten()
                });
        }
        self.play_current(cx);
    }

    pub(in crate::app) fn prefetch_queue(&mut self, cx: &mut Context<Self>) {
        if self.replacing_queue() {
            return;
        }
        let session = self.account.as_ref().map(|account| &account.session);
        if let Err(error) = prefetch_queue_source(
            &mut self.library.queue,
            &mut self.queue_source,
            &self.ratings,
            session,
        ) {
            self.error = Some(error);
            self.notify_playback(cx);
        }
    }

    pub(in crate::app) fn queue_source_result(
        &mut self,
        event: queue_source::Event,
        cx: &mut Context<Self>,
    ) {
        let session = self.account.as_ref().map(|account| &account.session);
        let session_rejected = event.rejected_for(session);
        let order_changed = event.order_changed();
        let previous_len = self.library.queue.tracks.len();
        let mut result = self
            .queue_source
            .apply(event, &mut self.library.queue, session);
        let grew = self.library.queue.tracks.len() > previous_len;
        if matches!(result, Ok(true)) && !grew && !order_changed && self.library.queue.incomplete {
            // Only the in-memory cursor advanced. Keep loading without saving the same
            // library or restarting the pending Next action.
            result = prefetch_queue_source(
                &mut self.library.queue,
                &mut self.queue_source,
                &self.ratings,
                session,
            )
            .map(|()| false);
        }
        // Shuffled continuations can insert songs ahead of existing drag indices.
        if self.library.queue.shuffled && grew {
            self.cancel_queue_drag();
        }
        match result {
            Ok(false) => return,
            Ok(true) => {
                if self.library.queue.tracks.is_empty() && !self.library.queue.incomplete {
                    self.clear_queue(cx);
                    return;
                }
                // Local shuffle loads every page in succession. Sharing a snapshot
                // on each page forces the next one to copy the whole queue.
                if !self.queue_source.loading() {
                    self.save();
                } else if self.shuffle_checkpoint.is_none() {
                    self.save_shuffle_after(Duration::from_secs(5), cx);
                }
                if let Some(intent) = self.take_queue_advance() {
                    self.advance_queue(intent, cx);
                } else {
                    self.prefetch_queue(cx);
                    self.extend_autoplay(cx);
                }
            }
            Err(error) => {
                if session_rejected {
                    self.refresh_session(false, cx);
                    if matches!(
                        self.account_operation,
                        Some(AccountOperation::Refreshing { .. })
                    ) {
                        self.notice = Some("Reconnecting account…".into());
                        self.notify_playback(cx);
                        return;
                    }
                }
                if let Some(PendingAdvance::Queue { failed_at, .. }) = &mut self.pending_advance {
                    *failed_at = Some(SystemTime::now());
                    self.playback = Playback::Stopped;
                    self.notice = None;
                }
                if pages::is_offline(&error) {
                    self.connection_lost(cx);
                } else {
                    self.error = Some(error);
                }
            }
        }
        self.notify_playback(cx);
    }

    pub(in crate::app) fn retry_queue(&mut self, cx: &mut Context<Self>) {
        if self.account_operation.is_some() {
            return;
        }
        let Some(error) = self.queue_source.error().map(str::to_owned) else {
            return;
        };
        let session = self.account.as_ref().map(|account| &account.session);
        match self.queue_source.load(session, true) {
            Ok(true) => {
                if self.error.as_ref() == Some(&error) {
                    self.error = None;
                }
                if let Some(PendingAdvance::Queue { intent, failed_at }) = &mut self.pending_advance
                {
                    *failed_at = None;
                    self.playback = intent.waiting_playback();
                    self.notice = Some("Loading more queued songs".into());
                }
            }
            Ok(false) => {}
            Err(error) => self.error = Some(error),
        }
        self.notify_playback(cx);
    }

    pub(in crate::app) fn play_recommendation(&mut self, index: usize, cx: &mut Context<Self>) {
        let layout = self.up_next_layout();
        let Some(track) = self.autoplay_tracks.remove(index) else {
            return;
        };
        self.autoplay_tracks.drain(..index);
        let selected = self.library.queue.tracks.len();
        self.library.queue.tracks_mut().push(Arc::new(track));
        self.follow_autoplay_focus(layout);
        self.play_queue_row(selected, cx);
    }

    pub(in crate::app) fn remove_recommendation(&mut self, id: &str, cx: &mut Context<Self>) {
        self.autoplay_tracks.retain(|track| track.id != id);
        self.extend_autoplay(cx);
        self.notify_playback(cx);
    }

    fn filtering_queue(&self) -> bool {
        matches!(
            self.radio_request,
            Some(RadioRequest::Chip(_, ChipSection::Queue))
        )
    }

    /// Reload a mix through one of its filters, from the playing song. A mix in
    /// the queue replaces the songs after the current one, as on the web, and a
    /// song played on its own replaces its autoplay songs.
    pub(in crate::app) fn select_queue_chip(
        &mut self,
        section: ChipSection,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        // These filters belong to the old mix until the new playlist arrives.
        if self.replacing_queue() {
            return;
        }
        let chips = match section {
            ChipSection::Queue => &self.library.queue.chips,
            ChipSection::Autoplay => &self.autoplay_chips,
        };
        let Some(chip) = chips.get(index).filter(|chip| !chip.selected).cloned() else {
            return;
        };
        let Some(current) = self.library.queue.current().cloned() else {
            return;
        };
        // A newer radio request or a reset makes this answer stale.
        let id = self.radio_generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.library.queue.additions = None;
        self.radio_request = Some(RadioRequest::Chip(id, section));
        let session = self.account.as_ref().map(|account| account.session.clone());
        let request_session = session.clone();
        let load = cx.background_executor().spawn(async move {
            Catalog::new().and_then(|catalog| {
                catalog
                    .for_session(request_session)
                    .watch_chip(&chip, &current)
            })
        });
        cx.spawn(async move |view, cx| {
            let result = load.await;
            view.update(cx, |view, cx| {
                view.queue_chip_loaded(index, id, session, result, cx)
            })
        })
        .detach();
        self.notify_playback(cx);
    }

    pub(in crate::app) fn queue_chip_loaded(
        &mut self,
        index: usize,
        id: u64,
        session: Option<Arc<Session>>,
        result: anyhow::Result<Watch>,
        cx: &mut Context<Self>,
    ) {
        let Some(RadioRequest::Chip(pending, section)) = self.radio_request else {
            return;
        };
        if id != pending {
            return;
        }
        self.radio_request = None;
        let current = self.library.queue.current().map(|track| &track.id);
        let same_account = match (&session, &self.account) {
            (None, None) => true,
            (Some(requested), Some(account)) => Arc::ptr_eq(requested, &account.session),
            _ => false,
        };
        let watch = match result {
            Ok(watch)
                if same_account && watch.current.as_ref().map(|track| &track.id) == current =>
            {
                watch
            }
            other => {
                self.library.queue.additions = None;
                if let Err(error) = other {
                    if chip_error_needs_session_refresh(same_account, &error) {
                        self.refresh_session(false, cx);
                        if matches!(
                            self.account_operation,
                            Some(AccountOperation::Refreshing { .. })
                        ) {
                            self.notify_playback(cx);
                            return;
                        }
                    }
                    self.error = Some(format!("Could not load this mix: {error:#}"));
                }
                self.resume_autoplay(cx);
                self.notify_playback(cx);
                return;
            }
        };
        let upcoming = watch
            .current_index
            .map_or(&[][..], |current| &watch.queue[current + 1..]);
        match section {
            ChipSection::Queue => {
                self.cancel_queue_drag();
                self.dismiss_order_toast(cx);
                self.library.queue.replace_upcoming(upcoming.to_vec());
                self.queue_source
                    .attach_watch(&mut self.library.queue, &watch, session);
                self.library.queue.radio_shuffle = if self.account.is_none()
                    && watch
                        .source_target
                        .as_ref()
                        .is_some_and(WatchTarget::is_generated)
                {
                    watch.shuffle.clone().map(RadioShuffle::Issued)
                } else {
                    None
                };
                for (position, chip) in self.library.queue.chips.iter_mut().enumerate() {
                    chip.selected = position == index;
                }
                self.queue_changed(cx);
            }
            ChipSection::Autoplay => {
                if apply_autoplay_chip(
                    &self.library.queue,
                    &mut self.autoplay_tracks,
                    &mut self.autoplay_chips,
                    &mut self.radio,
                    upcoming,
                    watch.continuation.clone(),
                    index,
                ) && self.pending_advance.is_none()
                {
                    self.extend_autoplay(cx);
                }
                self.resume_autoplay(cx);
                self.notify_playback(cx);
            }
        }
    }

    pub(in crate::app) fn clear_queue(&mut self, cx: &mut Context<Self>) {
        self.dismiss_order_toast(cx);
        self.close_player_page();
        self.stop_playback(cx);
        self.queue_source.cancel();
        self.track_state.cancel();
        self.track_state_pending = None;
        self.library.queue = Default::default();
        self.media_pair = None;
        self.save();
        self.notify_playback(cx);
    }

    pub(in crate::app) fn dismiss_queue_with_undo(&mut self, cx: &mut Context<Self>) {
        let previous = self.library.queue.clone();
        let position = if self.plays_live() {
            0.
        } else {
            self.seek_position()
        };
        let measured_duration = self.measured_duration.clone();
        self.clear_queue(cx);
        if !previous.tracks.is_empty() {
            self.show_action_toast(
                "Queue dismissed",
                ToastAction::RestoreQueue {
                    previous: Box::new(previous),
                    position,
                    measured_duration,
                },
                cx,
            );
        }
    }

    pub(in crate::app) fn toggle_autoplay(&mut self, cx: &mut Context<Self>) {
        self.library.autoplay = !self.library.autoplay;
        if self.library.autoplay {
            self.extend_autoplay(cx);
        } else {
            if !self.library.autoplay_notice_seen {
                self.library.autoplay_notice_seen = true;
                self.autoplay_notice_open = true;
            }
            if self
                .pending_advance
                .is_some_and(PendingAdvance::is_autoplay)
            {
                self.playback = Playback::Stopped;
            }
            self.reset_radio();
        }
        self.save_preferences();
        self.notify_playback(cx);
    }

    pub(in crate::app) fn play_item(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(route) = self.row_route(index) {
            self.navigate(route, cx);
            return;
        }
        let Some(Row::Track(track)) = self.row_item(index) else {
            return;
        };
        if track.details.unavailable {
            return;
        }
        let page_queue = match &self.route {
            Route::Browse(link) => ["VL", "MPRE", "MPSP", "MPED"]
                .iter()
                .any(|prefix| link.id.starts_with(prefix)),
            Route::Liked | Route::Recent | Route::Saved | Route::Library(_) => true,
            _ => false,
        };
        if page_queue {
            if let Some(selected) = Row::track_index(self.row_items(), index) {
                self.replace_page_queue(selected, cx);
            }
            return;
        }
        self.play_track(track.as_ref().clone(), cx);
    }

    /// Play one track as a new queue, keeping its issued playlist when it has one.
    pub(in crate::app) fn play_track(&mut self, track: Track, cx: &mut Context<Self>) {
        let mode = if track
            .details
            .watch
            .as_ref()
            .is_some_and(|target| !target.is_single_video())
        {
            WatchMode::Issued
        } else {
            WatchMode::Details
        };
        self.reset_radio();
        self.queue_source.cancel();
        self.pending_advance = None;
        self.now_playing = None;
        self.cancel_queue_drag();
        self.library.queue.replace(vec![track], 0);
        self.listening.restored = None;
        self.open_player_on_queue = false;
        self.player_open = true;
        self.play_current_resuming(false, mode, cx);
    }

    pub(in crate::app) fn waiting_for_watch(&self) -> bool {
        self.watch_pending.is_some()
            && self.active_id.is_none()
            && matches!(self.playback, Playback::Loading { .. })
    }

    pub(in crate::app) fn pending_playback_query(&self) -> Option<&PlaybackQuery> {
        self.watch_pending
            .as_ref()
            .map(|pending| &pending.request)
            .or(match &self.account_operation {
                Some(
                    AccountOperation::Refreshing { resume, .. }
                    | AccountOperation::Activating { resume, .. }
                    | AccountOperation::RefreshFailed { resume },
                ) => match resume {
                    Some(PlaybackIntent::Queue { query, .. }) => Some(query),
                    _ => None,
                },
                _ => None,
            })
    }

    pub(in crate::app) fn replacing_queue(&self) -> bool {
        self.pending_playback_query()
            .is_some_and(PlaybackQuery::replaces_queue)
    }

    pub(in crate::app) fn skip_next(&mut self, cx: &mut Context<Self>) {
        if self.transport().can_go_next {
            self.next(false, cx);
        }
    }

    pub(in crate::app) fn next(&mut self, natural: bool, cx: &mut Context<Self>) {
        self.finish_listening(natural);
        let chosen = |playback| {
            if natural {
                playback
            } else {
                skip_playback(playback)
            }
        };
        let playback = chosen(self.playback);
        if let Some(resume) = self
            .account_operation
            .as_mut()
            .and_then(AccountOperation::pending_playback)
        {
            let intent = QueueAdvance { natural, playback };
            match resume {
                Some(PlaybackIntent::Queue { advance, .. }) => *advance = Some(intent),
                Some(PlaybackIntent::Track(track)) => track.advance = Some(intent),
                Some(PlaybackIntent::Advance(pending)) => *pending = intent,
                None => *resume = Some(PlaybackIntent::Advance(intent)),
            }
            self.playback = intent.waiting_playback();
            self.stop_stream();
            self.finish_deferred_playback_input(cx);
            return;
        }
        let playback = self
            .pending_advance
            .take()
            .map_or(self.playback, |pending| pending.intent().playback);
        let playback = chosen(playback);
        self.advance_queue(QueueAdvance { natural, playback }, cx);
    }

    pub(in crate::app) fn advance_queue(
        &mut self,
        intent: QueueAdvance,
        cx: &mut Context<Self>,
    ) -> bool {
        let pending = self.watch_pending.as_ref().map(|pending| &pending.request);
        let wait_for_queue = pending.is_some_and(PlaybackQuery::replaces_queue)
            || (matches!(
                pending,
                Some(PlaybackQuery::Watch {
                    mode: WatchMode::Issued,
                    ..
                })
            ) && self
                .library
                .queue
                .next_index(Repeat::Off, false, |track| {
                    is_disliked(&self.ratings, track)
                })
                .is_none());
        if !wait_for_queue && self.advance_with_autoplay(intent.natural) {
            self.follow_queue_selection(intent.playback, cx);
            return true;
        }
        self.stop_stream();
        self.playback = Playback::Stopped;
        self.position = if intent.natural {
            self.transport().duration
        } else {
            0.
        };
        self.notice = None;
        if wait_for_queue {
            self.pending_advance = Some(PendingAdvance::Queue {
                intent,
                failed_at: None,
            });
            self.playback = intent.waiting_playback();
            self.notice = Some("Loading more queued songs".into());
            self.notify_playback(cx);
            return false;
        }
        if self.library.queue.incomplete {
            self.take_autoplay_advance();
            let session = self.account.as_ref().map(|account| &account.session);
            self.queue_source.restore(&mut self.library.queue, session);
            let error = self.queue_source.error().map(str::to_owned);
            let retry = !intent.natural || self.queue_source.retryable_failure();
            match self.queue_source.load(session, retry) {
                Ok(true) => {
                    if self.error == error {
                        self.error = None;
                    }
                    self.pending_advance = Some(PendingAdvance::Queue {
                        intent,
                        failed_at: None,
                    });
                    self.playback = intent.waiting_playback();
                    self.notice = Some("Loading more queued songs".into());
                }
                Ok(false) => {
                    self.error =
                        Some("Open the page this queue came from to load the rest of it.".into())
                }
                Err(error) => self.error = Some(error),
            }
            self.notify_playback(cx);
            return false;
        }
        let mut advanced = false;
        if self.library.music_autoplay() {
            self.pending_advance = Some(PendingAdvance::Autoplay(intent));
            self.extend_autoplay(cx);
            advanced = self.resume_autoplay(cx);
        }
        self.notify_playback(cx);
        advanced
    }

    pub(in crate::app) fn previous(&mut self, cx: &mut Context<Self>) {
        if !self.transport().can_go_previous {
            return;
        }
        let restart = !self.plays_live() && self.playback_position() > PREVIOUS_RESTART_SECONDS;
        if restart && self.can_seek_restored() {
            // Clearing the queue position alone would expose the episode bookmark again.
            return self.seek_current(0., cx);
        }
        let playback = self
            .pending_advance
            .take()
            .map_or(self.playback, |pending| pending.intent().playback);
        if self.active_id.is_none() {
            let playback = if !restart && self.library.queue.previous() {
                skip_playback(playback)
            } else {
                playback
            };
            self.follow_queue_selection(playback, cx);
            return;
        }
        if restart {
            self.seek_current(0., cx);
        } else if self.library.queue.previous() {
            self.follow_queue_selection(skip_playback(playback), cx);
        }
    }

    pub(in crate::app) fn follow_queue_selection(
        &mut self,
        playback: Playback,
        cx: &mut Context<Self>,
    ) {
        if playback != Playback::Stopped {
            self.play_current_resuming(playback.is_paused(), WatchMode::Details, cx);
            return;
        }
        self.stop_playback(cx);
        self.load_current_details(cx);
        self.refresh_current_account(cx);
        self.prefetch_queue(cx);
        self.save_after_input();
    }

    /// Fetch the current song's lyrics, comments, related and mix without starting
    /// it, so a song waiting for Play shows its player page as the web does.
    pub(in crate::app) fn load_current_details(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.library.queue.current() else {
            return;
        };
        if self.current_watch().is_some()
            || self.watch_pending.as_ref().is_some_and(|pending| {
                !matches!(
                    &pending.request,
                    PlaybackQuery::Watch { track: requested, mode: WatchMode::Details }
                        if requested.id != track.id
                )
            })
        {
            return;
        }
        self.playback_request(
            PlaybackQuery::Watch {
                track: Box::new(track.clone()),
                mode: WatchMode::Details,
            },
            cx,
        );
    }

    pub(in crate::app) fn enqueue(&mut self, track: Track, cx: &mut Context<Self>) {
        let kind = if track.details.episode.is_some() {
            "Episode"
        } else {
            "Song"
        };
        self.add_to_queue(QueuePlace::End, vec![track], cx);
        self.show_toast(format!("{kind} added to queue"), cx);
    }

    pub(in crate::app) fn add_to_queue(
        &mut self,
        place: QueuePlace,
        tracks: impl IntoIterator<Item = impl Into<Arc<Track>>>,
        cx: &mut Context<Self>,
    ) {
        if place == QueuePlace::Next {
            self.cancel_queue_drag();
        }
        if self.filtering_queue() || self.replacing_queue() {
            self.library.queue.additions.get_or_insert_default();
        }
        let tracks: Vec<Arc<Track>> = tracks.into_iter().map(Into::into).collect();
        self.load_lengths(tracks.iter().map(Arc::as_ref), cx);
        self.library.queue.add(place, tracks);
        self.queue_changed(cx);
    }

    pub(in crate::app) fn load_lengths<'a>(
        &self,
        tracks: impl IntoIterator<Item = &'a Track>,
        cx: &mut Context<Self>,
    ) {
        let ids: Vec<_> = tracks
            .into_iter()
            .filter(|track| track.duration.is_none())
            .map(|track| track.id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        let session = self.account.as_ref().map(|account| account.session.clone());
        let load = cx.background_executor().spawn(async move {
            Catalog::new().and_then(|catalog| catalog.for_session(session).song_lengths(&ids))
        });
        cx.spawn(async move |view, cx| {
            // The songs still play without their lengths.
            let Ok(lengths) = load.await else { return };
            let _ = view.update(cx, |view, cx| {
                view.fill_lengths(&lengths);
                view.notify_playback(cx);
            });
        })
        .detach();
    }

    /// Load every song of an album or playlist, as the web does before
    /// Play next, Add to queue or Save to playlist, then act on them.
    pub(in crate::app) fn with_collection_tracks(
        &mut self,
        collection: &Collection,
        source: CollectionTrackSource,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Vec<Arc<Track>>, Option<&mut Window>, &mut Context<Self>) + 'static,
    ) {
        let link = BrowseLink::new(collection.id.clone(), collection.title.clone());
        let displayed = (source == CollectionTrackSource::ReusePage
            && self.sync.page_fetched_at.is_some()
            && self.sync.page_error.is_none()
            && !self.catalog_requests.is_loading(CatalogTarget::Page))
        .then_some((&self.route, &self.page, self.account.is_some()));
        let load = collection_track_task(displayed, &link, || {
            let session = self.account.as_ref().map(|account| account.session.clone());
            let shared = self.session.clone();
            let link = link.clone();
            cx.background_executor().spawn(async move {
                // Signing out must stop the remaining signed-in page requests. A renewed
                // session replaces the shared one without signing out.
                let signed_in =
                    || session.is_none() || shared.read().is_ok_and(|shared| shared.is_some());
                Catalog::new().and_then(|catalog| {
                    catalog
                        .for_session(session.clone())
                        .collection_tracks(&link, signed_in)
                })
            })
        });
        self.apply_collection_tracks(load, cx, then).detach();
    }

    pub(in crate::app) fn apply_collection_tracks(
        &self,
        load: Task<anyhow::Result<Vec<Arc<Track>>>>,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Vec<Arc<Track>>, Option<&mut Window>, &mut Context<Self>) + 'static,
    ) -> Task<()> {
        let account_revision = self.account_revision;
        cx.spawn(async move |view, cx| {
            let tracks = load.await;
            let _ = Self::update_with_window(&view, cx, |view, window, cx| {
                if view.account_revision != account_revision {
                    return;
                }
                match tracks {
                    Ok(tracks) => then(view, tracks, window, cx),
                    Err(error) => {
                        view.error = Some(pages::error_summary(&format!("{error:#}")));
                        cx.notify();
                    }
                }
            });
        })
    }

    pub(in crate::app) fn queue_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(intent) = self.take_queue_advance() {
            self.advance_queue(intent, cx);
        } else if !self.resume_autoplay(cx) {
            self.extend_autoplay(cx);
        }
        if self.playback == Playback::Stopped
            && self.library.queue.current().is_none()
            && self.library.queue.select(0)
        {
            self.position = 0.;
        }
        self.prefetch_queue(cx);
        self.save();
        self.notify_playback(cx);
    }

    pub(in crate::app) fn remove_queue_track(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.library.queue.tracks.len() {
            return;
        }
        self.cancel_queue_drag();
        let queue = &self.library.queue;
        if queue.tracks.len() == 1
            && queue.index == Some(0)
            && self.library.music_autoplay()
            && self.library.repeat != Repeat::All
            && !self.replacing_queue()
            && self
                .autoplay_tracks
                .iter()
                .any(|track| !is_disliked(&self.ratings, track))
        {
            // Autoplay continues from the only song, so it moves on before that song goes.
            self.finish_listening(false);
            let playback = self.playback;
            self.advance_queue(
                QueueAdvance {
                    natural: false,
                    playback,
                },
                cx,
            );
        }
        let previous_id = self.library.queue.current().map(|track| track.id.clone());
        let removed_current = self.library.queue.remove(index);
        // The visible rows still belong to the old queue. Only Next should
        // advance past the first song of the pending replacement.
        if self.replacing_queue() {
            self.save();
            self.notify_playback(cx);
            return;
        }
        if self.library.queue.tracks.is_empty() && !self.library.queue.incomplete {
            self.clear_queue(cx);
            return;
        }
        let mut stopped_without_advance = false;
        if removed_current {
            // Continue from the row before it, as Next would, so the last row
            // reaches Autoplay or Repeat All instead of replaying the one above.
            let queue = &mut self.library.queue;
            queue.index = index.checked_sub(1);
            // Next never wraps onto its current row, but this row was not
            // playing: Repeat All may return to it when nothing else can play.
            let skip = |track: &Track| is_disliked(&self.ratings, track);
            if self.library.repeat == Repeat::All
                && !queue.incomplete
                && queue.next_index(Repeat::All, false, skip).is_none()
                && queue.current().is_some_and(|track| !skip(track))
            {
                queue.index = None;
            }
            self.finish_listening(false);
            self.forget_last_position();
            let playback = self
                .pending_advance
                .take()
                .map_or(self.playback, |pending| pending.intent().playback);
            stopped_without_advance = !self.advance_queue(
                QueueAdvance {
                    natural: false,
                    playback,
                },
                cx,
            );
        }
        self.queue_changed(cx);
        if stopped_without_advance
            && self.playback == Playback::Stopped
            && self.pending_advance.is_none()
            && let Some(current) = self.library.queue.current()
            && Some(current.id.as_str()) != previous_id.as_deref()
        {
            self.load_current_details(cx);
            self.refresh_current_account(cx);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum CollectionTrackSource {
    ReusePage,
    Browse,
}

fn collection_track_task(
    displayed: Option<(&Route, &Page, bool)>,
    target: &BrowseLink,
    fetch: impl FnOnce() -> Task<anyhow::Result<Vec<Arc<Track>>>>,
) -> Task<anyhow::Result<Vec<Arc<Track>>>> {
    if let Some((route, page, signed_in)) = displayed
        && route.collection_browse_id(signed_in) == Some(target.id.as_str())
        && match route {
            Route::Browse(link) => {
                link.params == target.params && link.chart_country == target.chart_country
            }
            _ => target.params.is_none() && target.chart_country.is_none(),
        }
        && page.header.is_some()
        && page.continuation.is_none()
        && !page.retained_previous_tail
        // A fresh collection browse uses the service's default order.
        && (page.playlist_sort.is_empty()
            || page.playlist_sort.iter().any(|choice| choice.selected && choice.label == "Default ordering"))
    {
        Task::ready(Ok(page.playable_tracks().cloned().collect()))
    } else {
        fetch()
    }
}

#[cfg(test)]
mod collection_track_requests {
    use super::{Route, collection_track_task};
    use crate::{
        app::sync::tests::page,
        catalog::{BrowseLink, Continuation, parse_page},
    };
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };

    #[test]
    fn complete_collection_skips_browse_and_partial_or_sorted_pages_fetch() {
        let fixture =
            serde_json::from_str(include_str!("../../fixtures/charts/chart_playlist.json"))
                .unwrap();
        let mut complete = parse_page(&fixture, "Playlist").unwrap();
        complete.shelves = page(2, false).shelves;
        complete.continuation = None;
        let first = complete.shelves[0].items[0].clone();
        complete.shelves[0].items.push(first);
        let playlist = BrowseLink::new("VLPLfixture", "Playlist");
        let album = BrowseLink::new("MPREb_fixture", "Album");
        let mut album_page = complete.clone();
        album_page.playlist_sort.clear();
        let route = Route::Browse(playlist.clone());
        let album_route = Route::Browse(album.clone());
        let mut partial = complete.clone();
        partial.continuation =
            Some(Continuation::from_response("tail", &serde_json::json!({}), None).unwrap());
        let mut sorted = complete.clone();
        for choice in &mut sorted.playlist_sort {
            choice.selected = choice.label == "Title";
        }
        let mut merged = complete.clone();
        merged.retained_previous_tail = true;
        let mut requests = 0;
        let liked = BrowseLink::new("VLLM", "Liked Music");
        for (shown, target, expected_requests) in [
            (Some((&route, &complete, false)), &playlist, 0),
            (Some((&album_route, &album_page, false)), &album, 0),
            (Some((&Route::Liked, &complete, true)), &liked, 0),
            (Some((&Route::Liked, &complete, false)), &liked, 1),
            (Some((&route, &partial, false)), &playlist, 1),
            (Some((&route, &sorted, false)), &playlist, 1),
            (Some((&route, &merged, false)), &playlist, 1),
            (Some((&route, &complete, false)), &album, 1),
            (None, &playlist, 1),
        ] {
            let before = requests;
            let task = collection_track_task(shown, target, || {
                requests += 1;
                gpui::Task::ready(Ok(Vec::new()))
            });
            assert_eq!(requests - before, expected_requests);
            let Poll::Ready(Ok(tracks)) = pin!(task).poll(&mut Context::from_waker(Waker::noop()))
            else {
                panic!("Expected collection tracks");
            };
            if expected_requests == 0 {
                let titles: Vec<_> = tracks.iter().map(|track| track.title.as_str()).collect();
                assert_eq!(titles, ["Song 1", "Song 2", "Song 1"]);
            } else {
                assert!(tracks.is_empty());
            }
        }
    }
}

pub(in crate::app) fn append_recommendations(
    queue: &Queue,
    recommendations: &mut VecDeque<Track>,
    tracks: impl IntoIterator<Item = Track>,
) {
    let mut incoming = Vec::new();
    let mut keep = HashSet::new();
    for track in tracks {
        if keep.insert(track.id.clone()) {
            incoming.push(track);
        }
    }
    if incoming.is_empty() {
        return;
    }
    for track in queue.iter().chain(recommendations.iter()) {
        keep.remove(&track.id);
        if keep.is_empty() {
            return;
        }
    }
    recommendations.extend(
        incoming
            .into_iter()
            .filter(|track| keep.contains(&track.id)),
    );
}

fn retain_artist_links(issued: &mut Track, queued: &Track) {
    if issued.details.artist_id.is_none() {
        issued
            .details
            .artist_id
            .clone_from(&queued.details.artist_id);
    }
    if issued.details.byline.is_none() {
        issued.artist.clone_from(&queued.artist);
        issued.details.credits.clone_from(&queued.details.credits);
        issued.details.links.clone_from(&queued.details.links);
    } else if let Some(credits) = &mut issued.details.credits {
        credits.enrich(&queued.artist_runs());
    }
}

pub(in crate::app) fn adopt_watch_queue(
    queue: &mut Queue,
    watch: &Watch,
    update: QueueUpdate,
) -> Result<bool, String> {
    if update == QueueUpdate::Preserve {
        return Ok(false);
    }
    if update == QueueUpdate::Adopt
        && (queue.tracks.len() != 1
            || !queue
                .current()
                .zip(watch.current.as_ref())
                .is_some_and(|(current, issued)| current.id == issued.id))
    {
        return Ok(false);
    }
    let index = watch
        .current_index
        .ok_or("YouTube Music did not include the requested song in its playback queue")?;
    queue.replace(watch.queue.clone(), index);
    queue.playing_from = watch.source.clone();
    queue.playlist = watch
        .source_target
        .as_ref()
        .and_then(WatchTarget::playlist)
        .map(str::to_owned);
    queue.chips = watch.chips.clone();
    Ok(true)
}

pub(in crate::app) struct PlaybackJobs {
    background: PlaybackLane,
    queue_start: PlaybackLane,
    presses: Option<Arc<QueuePresses>>,
}

/// How long a button may be held before its click asks for the queue again.
const QUEUE_PRESS_LIFETIME: Duration = Duration::from_secs(5);

/// Fetches a queue while the pointer rests on its play button or holds it, for the click to
/// pick up.
struct QueuePresses {
    fetch: Box<dyn Fn(PlaybackJob) -> PlaybackResult + Send + Sync>,
    latest: Mutex<Option<PressedQueue>>,
}

struct PressedQueue {
    query: PlaybackQuery,
    account_revision: u64,
    session: Option<Arc<Session>>,
    expires: Instant,
    /// Names the song the queue starts with once it arrives, to whoever looks it up first.
    first: async_channel::Receiver<String>,
    fetched: thread::JoinHandle<PlaybackResult>,
}

impl PressedQueue {
    fn answers(&self, job: &PlaybackJob) -> bool {
        self.account_revision == job.account_revision
            && self.session.as_ref().map(Arc::as_ptr) == job.session.as_ref().map(Arc::as_ptr)
            && Instant::now() < self.expires
            && self.query.starts_same_queue(&job.query)
    }
}

impl QueuePresses {
    fn rest(self: &Arc<Self>, job: PlaybackJob) -> async_channel::Receiver<String> {
        if let Some(latest) = self.latest().as_ref().filter(|latest| latest.answers(&job)) {
            return latest.first.clone();
        }
        self.start(job, read_ahead::KEEP)
    }

    /// Returns the first song of a queue that arrived while the pointer rested, unless its
    /// stream was already looked up.
    fn press(self: &Arc<Self>, job: PlaybackJob) -> Option<String> {
        if let Some(rested) = self.latest().as_mut().filter(|latest| latest.answers(&job)) {
            rested.expires = rested.expires.max(Instant::now() + QUEUE_PRESS_LIFETIME);
            return rested.first.try_recv().ok();
        }
        self.start(job, QUEUE_PRESS_LIFETIME);
        None
    }

    fn start(
        self: &Arc<Self>,
        job: PlaybackJob,
        lifetime: Duration,
    ) -> async_channel::Receiver<String> {
        let query = job.query.clone();
        let account_revision = job.account_revision;
        let session = job.session.clone();
        let (arrived, first) = async_channel::bounded(1);
        let presses = self.clone();
        // A fetch that fails at once waits for this to find itself in `latest`.
        let mut latest = self.latest();
        let fetched =
            thread::Builder::new()
                .name("queue-press".into())
                .spawn(move || {
                    let result = (presses.fetch)(job);
                    match result.first_song() {
                        Some(song) => {
                            let _ = arrived.try_send(song.to_owned());
                        }
                        // A click after a failure asks again. One already waiting reports it.
                        None => drop(presses.latest().take_if(|latest| {
                            latest.fetched.thread().id() == thread::current().id()
                        })),
                    }
                    result
                });
        // Without a thread to spare, the click fetches the queue itself.
        *latest = fetched.ok().map(|fetched| PressedQueue {
            query,
            account_revision,
            session,
            expires: Instant::now() + lifetime,
            first: first.clone(),
            fetched,
        });
        first
    }

    fn latest(&self) -> MutexGuard<'_, Option<PressedQueue>> {
        self.latest.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn fetch(&self, job: PlaybackJob) -> PlaybackResult {
        let pressed = self.latest().take();
        if let Some(pressed) = pressed.filter(|pressed| pressed.answers(&job))
            && let Ok(result) = pressed.fetched.join()
        {
            return result.numbered(job.id);
        }
        (self.fetch)(job)
    }
}

#[derive(Clone)]
struct PlaybackLane {
    sender: async_channel::Sender<PlaybackJob>,
    pending: async_channel::Receiver<PlaybackJob>,
}

impl PlaybackLane {
    #[expect(
        clippy::expect_used,
        reason = "playback workers are required to run the app"
    )]
    fn start(
        name: &str,
        workers: usize,
        results: async_channel::Sender<PlaybackResult>,
        playback_generation: Arc<AtomicU64>,
        radio_generation: Arc<AtomicU64>,
        fetch: impl Fn(PlaybackJob) -> PlaybackResult + Clone + Send + 'static,
    ) -> Self {
        let (sender, pending) = async_channel::bounded::<PlaybackJob>(1);
        for _ in 0..workers {
            let receiver = pending.clone();
            let results = results.clone();
            let playback_generation = playback_generation.clone();
            let radio_generation = radio_generation.clone();
            let fetch = fetch.clone();
            thread::Builder::new()
                .name(name.into())
                .spawn(move || {
                    while let Ok(job) = receiver.recv_blocking() {
                        let generation = if matches!(job.query, PlaybackQuery::More(_)) {
                            &radio_generation
                        } else {
                            &playback_generation
                        };
                        if job.id == generation.load(Ordering::Relaxed)
                            && results.send_blocking(fetch(job)).is_err()
                        {
                            break;
                        }
                    }
                })
                .expect("start playback worker");
        }
        Self { sender, pending }
    }
}

impl PlaybackJobs {
    fn start(
        playback_generation: &Arc<AtomicU64>,
        radio_generation: &Arc<AtomicU64>,
        fetch: impl Fn(PlaybackJob) -> PlaybackResult + Clone + Send + Sync + 'static,
    ) -> (Self, async_channel::Receiver<PlaybackResult>) {
        let (results, completed) = async_channel::unbounded();
        let background = PlaybackLane::start(
            "playback-details",
            1,
            results.clone(),
            playback_generation.clone(),
            radio_generation.clone(),
            fetch.clone(),
        );
        let presses = Arc::new(QueuePresses {
            fetch: Box::new(fetch),
            latest: Mutex::default(),
        });
        let pressed = presses.clone();
        let queue_start = PlaybackLane::start(
            "queue-start",
            // One may still be busy with a queue that the latest click replaced.
            2,
            results,
            playback_generation.clone(),
            radio_generation.clone(),
            move |job| pressed.fetch(job),
        );
        (
            Self {
                background,
                queue_start,
                presses: Some(presses),
            },
            completed,
        )
    }

    fn submit(&self, job: PlaybackJob) -> bool {
        // Queue starts need a catalog result before playback can begin. Song
        // details and radio continuations run alongside the current song.
        let lane = if job.query.replaces_queue() {
            &self.queue_start
        } else {
            &self.background
        };
        lane.sender.try_send(job).is_ok()
    }

    /// Fetches the queue of the button the pointer rests on, and names its first song.
    pub(in crate::app) fn rest(&self, job: PlaybackJob) -> Option<async_channel::Receiver<String>> {
        Some(self.presses.as_ref()?.rest(job))
    }

    fn press(&self, job: PlaybackJob) -> Option<String> {
        self.presses.as_ref()?.press(job)
    }

    /// Drops a queue fetched before a change that it may not show.
    pub(in crate::app) fn forget_rested(&self) {
        if let Some(presses) = &self.presses {
            presses.latest().take();
        }
    }

    fn is_empty(&self) -> bool {
        self.background.pending.is_empty() && self.queue_start.pending.is_empty()
    }

    fn discard_pending(&self) -> Option<PlaybackJob> {
        let background = self.background.pending.try_recv().ok();
        let _ = self.queue_start.pending.try_recv();
        background
    }

    #[cfg(all(test, unix))]
    pub(in crate::app) fn capture(
        sender: async_channel::Sender<PlaybackJob>,
        pending: async_channel::Receiver<PlaybackJob>,
    ) -> Self {
        let lane = PlaybackLane { sender, pending };
        Self {
            background: lane.clone(),
            queue_start: lane,
            presses: None,
        }
    }

    #[cfg(all(test, unix))]
    pub(in crate::app) fn captured(&self) -> &async_channel::Receiver<PlaybackJob> {
        &self.background.pending
    }
}

fn fetch_playback(mut job: PlaybackJob) -> PlaybackResult {
    let catalog = Catalog::with_session(job.session.take());
    let result = match &mut job.query {
        PlaybackQuery::Watch { track, mode } => {
            catalog.and_then(|catalog| catalog.watch(track, *mode))
        }
        PlaybackQuery::Playlist(target) => {
            catalog.and_then(|catalog| catalog.watch_playlist(target))
        }
        PlaybackQuery::Collection(collection) => {
            catalog.and_then(|catalog| collection.watch(&catalog))
        }
        PlaybackQuery::More(continuation) => {
            let result = catalog.and_then(|catalog| catalog.watch_more(continuation));
            return PlaybackResult::More {
                id: job.id,
                session_rejected: result.as_ref().is_err_and(auth::session_was_rejected),
                result: result.map_err(|error| format!("{error:#}")),
            };
        }
    };
    job.watch_result(result)
}

pub(in crate::app) struct PlaybackChannels {
    pub(in crate::app) playback_jobs: PlaybackJobs,
    pub(in crate::app) playback_generation: Arc<AtomicU64>,
    pub(in crate::app) radio_generation: Arc<AtomicU64>,
}

impl PlaybackChannels {
    pub(in crate::app) fn start(cx: &mut Context<Music>) -> Self {
        let playback_generation = Arc::new(AtomicU64::new(0));
        let radio_generation = Arc::new(AtomicU64::new(0));
        let (playback_jobs, playback_completed) =
            PlaybackJobs::start(&playback_generation, &radio_generation, fetch_playback);
        cx.spawn(async move |view, cx| {
            while let Ok(result) = playback_completed.recv().await {
                if view
                    .update(cx, |view, cx| view.playback_result(result, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Self {
            playback_jobs,
            playback_generation,
            radio_generation,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum PostWatchAction {
    Advance(QueueAdvance),
    ReplaceAndPlay { swap_media: bool },
    SwitchMedia,
    Idle,
}

fn post_watch_action(
    update: QueueUpdate,
    advance: Option<QueueAdvance>,
    switch_mode: bool,
) -> PostWatchAction {
    if let Some(intent) = advance {
        PostWatchAction::Advance(intent)
    } else if update == QueueUpdate::Replace {
        PostWatchAction::ReplaceAndPlay {
            swap_media: switch_mode,
        }
    } else if switch_mode {
        PostWatchAction::SwitchMedia
    } else {
        PostWatchAction::Idle
    }
}

fn chip_error_needs_session_refresh(same_account: bool, error: &anyhow::Error) -> bool {
    same_account && auth::session_was_rejected(error)
}

fn apply_autoplay_chip(
    queue: &Queue,
    autoplay_tracks: &mut VecDeque<Track>,
    autoplay_chips: &mut [crate::watch::QueueChip],
    radio: &mut Option<WatchContinuation>,
    upcoming: &[Track],
    continuation: Option<WatchContinuation>,
    index: usize,
) -> bool {
    autoplay_tracks.clear();
    append_recommendations(queue, autoplay_tracks, upcoming.iter().cloned());
    *radio = continuation;
    for (position, chip) in autoplay_chips.iter_mut().enumerate() {
        chip.selected = position == index;
    }
    autoplay_tracks.is_empty() && radio.is_some()
}

#[cfg(test)]
mod playback_workers {
    use super::{
        Playback, PlaybackJob, PlaybackJobs, PlaybackQuery, PlaybackResult, PostWatchAction,
        QueueAdvance, QueueUpdate, apply_autoplay_chip, chip_error_needs_session_refresh,
        post_watch_action,
    };
    use crate::{
        auth,
        catalog::{PlaylistTarget, Track, WatchTarget},
        library::Queue,
        queue_source::tests::watch,
        watch::{MediaPair, QueueChip, WatchMode},
    };
    use std::{
        collections::VecDeque,
        sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
            mpsc,
        },
        time::Duration,
    };

    #[test]
    fn replace_in_video_mode_swaps_media_and_issues_only_one_details_request() {
        let song = watch(&["song0000001"], None, None).current.unwrap();
        let video = watch(&["video000001"], None, None).current.unwrap();
        let pair = MediaPair {
            song: song.clone(),
            video: video.clone(),
        };
        let mut queue = Queue::default();
        queue.replace(vec![song.clone()], 0);

        let action = post_watch_action(QueueUpdate::Replace, None, true);
        assert!(matches!(
            action,
            PostWatchAction::ReplaceAndPlay { swap_media: true }
        ));
        // Preserve/Adopt still delegates to SwitchMedia; pending advance still takes precedence.
        assert!(matches!(
            post_watch_action(QueueUpdate::Preserve, None, true),
            PostWatchAction::SwitchMedia
        ));
        assert!(matches!(
            post_watch_action(
                QueueUpdate::Replace,
                Some(QueueAdvance {
                    natural: false,
                    playback: Playback::Stopped,
                }),
                true,
            ),
            PostWatchAction::Advance(_)
        ));

        // Swapping directly before play_current_resuming issues one WatchMode::Details job.
        let mut details_requests = Vec::new();
        if let PostWatchAction::ReplaceAndPlay { swap_media } = action {
            if swap_media {
                let swapped =
                    super::super::switch_media_alternative(&mut queue, Some(&pair), true, 0.);
                assert_eq!(swapped, Some(0.));
            }
            details_requests.push((queue.current().unwrap().id.clone(), WatchMode::Details));
        }
        assert_eq!(details_requests, [(video.id, WatchMode::Details)]);
    }

    #[test]
    fn queue_chip_error_refreshes_session_only_when_rejected_for_same_account() {
        let rejected = anyhow::Error::new(auth::RejectedSession).context("loading mix chip");
        assert!(chip_error_needs_session_refresh(true, &rejected));
        assert!(!chip_error_needs_session_refresh(false, &rejected));
        assert!(!chip_error_needs_session_refresh(
            true,
            &anyhow::anyhow!("network timeout")
        ));
    }

    #[test]
    fn autoplay_chip_extends_only_when_all_tracks_are_filtered_and_continuation_exists() {
        let track = |id: &str| Track {
            id: id.into(),
            title: id.into(),
            artist: "Artist".into(),
            album: None,
            duration: None,
            thumbnail: None,
            details: Default::default(),
        };
        let chip = |label: &str, selected: bool| QueueChip {
            label: label.into(),
            target: WatchTarget::try_from(serde_json::json!({
                "playlistId": "RDATpYabcdefghijk"
            }))
            .unwrap(),
            selected,
        };
        let continuation = watch(&["aaaaaaaaaaa"], Some("next-page"), None).continuation;
        let mut queue = Queue::default();
        queue.replace(vec![track("aaaaaaaaaaa"), track("bbbbbbbbbbb")], 0);
        let mut autoplay_tracks = VecDeque::from([track("stale000001")]);
        let mut chips = vec![chip("All", true), chip("Discover", false)];
        let mut radio = None;

        // Every returned track is already in the queue while a continuation exists -> extend.
        assert!(apply_autoplay_chip(
            &queue,
            &mut autoplay_tracks,
            &mut chips,
            &mut radio,
            &[track("aaaaaaaaaaa"), track("bbbbbbbbbbb")],
            continuation.clone(),
            1,
        ));
        assert!(autoplay_tracks.is_empty());
        assert!(radio.is_some());
        assert!(!chips[0].selected && chips[1].selected);

        // Without a continuation, do not extend even when filtered empty.
        assert!(!apply_autoplay_chip(
            &queue,
            &mut autoplay_tracks,
            &mut chips,
            &mut radio,
            &[track("aaaaaaaaaaa")],
            None,
            1,
        ));

        // When a fresh track survives filtering, populate autoplay_tracks without extending.
        assert!(!apply_autoplay_chip(
            &queue,
            &mut autoplay_tracks,
            &mut chips,
            &mut radio,
            &[track("aaaaaaaaaaa"), track("fresh000001")],
            continuation,
            0,
        ));
        assert_eq!(
            autoplay_tracks
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>(),
            ["fresh000001"]
        );
        assert!(chips[0].selected && !chips[1].selected);
    }

    #[test]
    fn a_click_takes_over_the_queue_its_press_fetched() {
        let (requested, requests) = mpsc::channel();
        let (jobs, completed) = PlaybackJobs::start(
            &Arc::new(AtomicU64::new(7)),
            &Arc::new(AtomicU64::new(0)),
            move |job| {
                requested.send(job.id).unwrap();
                job.watch_result(Ok(watch(&["abcdefghijk"], None, None)))
            },
        );
        let playlist = |id: &str| {
            PlaybackQuery::Playlist(Arc::new(
                PlaylistTarget::from_navigation(&serde_json::json!({
                    "watchPlaylistEndpoint": {"playlistId": id}
                }))
                .unwrap(),
            ))
        };
        let job = |id, account_revision, query| PlaybackJob {
            id,
            account_revision,
            query,
            session: None,
        };
        let click = |account_revision, query| {
            assert!(jobs.submit(job(7, account_revision, query)));
            assert!(matches!(
                completed.recv_blocking().unwrap(),
                PlaybackResult::Watch {
                    id: 7,
                    result: Ok(_),
                    ..
                }
            ));
            requests.try_iter().collect::<Vec<_>>()
        };

        jobs.press(job(0, 0, playlist("PLfixture")));
        assert_eq!(click(0, playlist("PLfixture")), [0]);
        assert_eq!(click(0, playlist("PLfixture")), [7]);

        jobs.press(job(0, 0, playlist("PLfixture")));
        assert_eq!(requests.recv().unwrap(), 0);
        assert_eq!(click(0, playlist("PLother")), [7]);

        jobs.press(job(0, 0, playlist("PLfixture")));
        assert_eq!(requests.recv().unwrap(), 0);
        assert_eq!(click(1, playlist("PLfixture")), [7]);
    }

    #[test]
    fn a_second_playlist_starts_while_the_first_is_still_loading() {
        let (requested, requests) = mpsc::channel();
        let (release, held) = async_channel::bounded::<()>(1);
        let playback_generation = Arc::new(AtomicU64::new(1));
        let radio_generation = Arc::new(AtomicU64::new(0));
        let (jobs, _completed) =
            PlaybackJobs::start(&playback_generation, &radio_generation, move |job| {
                requested.send(job.id).unwrap();
                if job.id == 1 {
                    held.recv_blocking().unwrap();
                }
                job.watch_result(Ok(watch(&["abcdefghijk"], None, None)))
            });
        let start = |id, playlist| {
            playback_generation.store(id, Ordering::Relaxed);
            let playlist = PlaylistTarget::from_navigation(&serde_json::json!({
                "watchPlaylistEndpoint": {"playlistId": playlist}
            }))
            .unwrap();
            assert!(jobs.submit(PlaybackJob {
                id,
                account_revision: 0,
                query: PlaybackQuery::Playlist(playlist.into()),
                session: None,
            }));
            requests.recv_timeout(Duration::from_secs(2))
        };
        assert_eq!(start(1, "PLfirst").unwrap(), 1);
        let second = start(2, "PLsecond");
        release.send_blocking(()).unwrap();
        assert_eq!(second.expect("the second playlist waited for the first"), 2);
    }

    #[test]
    fn playlist_start_finishes_while_song_details_are_blocked() {
        let (requested, requests) = mpsc::channel();
        let (release, held) = async_channel::bounded::<()>(1);
        let playback_generation = Arc::new(AtomicU64::new(1));
        let radio_generation = Arc::new(AtomicU64::new(0));
        let (jobs, completed) =
            PlaybackJobs::start(&playback_generation, &radio_generation, move |job| {
                requested.send(job.id).unwrap();
                if matches!(job.query, PlaybackQuery::Watch { .. }) {
                    held.recv_blocking().unwrap();
                }
                job.watch_result(Ok(watch(&["abcdefghijk"], None, None)))
            });
        let submit = |id, query| {
            assert!(jobs.submit(PlaybackJob {
                id,
                account_revision: 0,
                query,
                session: None,
            }));
        };
        let timeout = Duration::from_secs(2);
        let track = watch(&["abcdefghijk"], None, None).current.unwrap();
        submit(
            1,
            PlaybackQuery::Watch {
                track: Box::new(track),
                mode: WatchMode::Details,
            },
        );
        assert_eq!(requests.recv_timeout(timeout).unwrap(), 1);
        let playlist = PlaylistTarget::from_navigation(&serde_json::json!({
            "watchPlaylistEndpoint": {"playlistId": "PLfixture"}
        }))
        .unwrap();
        playback_generation.store(2, Ordering::Relaxed);
        submit(2, PlaybackQuery::Playlist(playlist.into()));
        let next = requests.recv_timeout(timeout);
        assert_eq!(next.expect("playlist waited behind song details"), 2);
        assert!(matches!(
            completed.recv_blocking().unwrap(),
            PlaybackResult::Watch {
                id: 2,
                update: QueueUpdate::Replace,
                result: Ok(_),
                ..
            }
        ));
        release.send_blocking(()).unwrap();
        assert!(matches!(
            completed.recv_blocking().unwrap(),
            PlaybackResult::Watch { id: 1, .. }
        ));
    }
}

#[cfg(test)]
pub(in crate::app) mod artist_links {
    use super::{BrowseLink, Track, retain_artist_links};
    use serde_json::{Value, json};

    pub(in crate::app) fn run(label: &str, id: &str, params: &str) -> Value {
        json!({"text":label,"navigationEndpoint":{"browseEndpoint":{"browseId":id,"params":params}}})
    }

    pub(in crate::app) fn search(runs: &[Value]) -> Track {
        crate::catalog::parse_page(&json!({"contents":[{"musicShelfRenderer":{"contents":[{
            "musicResponsiveListItemRenderer":{"title":{"simpleText":"Song"},"playlistItemData":{"videoId":"abcdefghijk"},"subtitle":{"runs":runs}}
        }]}}]}),"Search").unwrap().tracks().remove(0)
    }

    pub(in crate::app) fn watch(runs: &[Value]) -> Track {
        let row = json!({"playlistPanelVideoRenderer":{"videoId":"abcdefghijk","selected":true,"title":{"simpleText":"Song"},"longBylineText":{"runs":runs}}});
        let tab = json!({"tabRenderer":{"content":{"musicQueueRenderer":{"content":{"playlistPanelRenderer":{"contents":[row]}}}}}});
        crate::watch::parse_playlist_watch(&json!({"contents":{"singleColumnMusicWatchNextResultsRenderer":{"tabbedRenderer":{"watchNextTabbedResultsRenderer":{"tabs":[tab]}}}}}), json!({"videoId":"abcdefghijk"}), None).unwrap().current.unwrap()
    }

    // Compare at every displayed byte, including plain separators and metadata.
    fn destinations(track: &Track) -> Vec<(u8, Option<BrowseLink>)> {
        track
            .visible_runs()
            .iter()
            .flat_map(|run| run.label().bytes().map(move |b| (b, run.link().cloned())))
            .collect()
    }

    #[test]
    fn each_artist_occurrence_opens_its_own_destination() {
        let names = ["A", "AB", "Å"];
        for count in 1..=3 {
            for mut code in 0..names.len().pow(count) {
                let labels: Vec<_> = (0..count)
                    .map(|_| {
                        let label = names[code % names.len()];
                        code /= names.len();
                        label
                    })
                    .collect();
                let runs = |mask: u32, source: &str| {
                    let mut runs = Vec::new();
                    for (i, &name) in labels.iter().enumerate() {
                        if i > 0 {
                            runs.push(json!({"text":" & "}));
                        }
                        runs.push(if mask & (1 << i) == 0 {
                            json!({"text":name})
                        } else {
                            run(name, &format!("UC{source}{i}"), source)
                        });
                    }
                    runs
                };
                for queue_mask in 0..1 << count {
                    let catalog = runs(queue_mask, "queue");
                    let mut subtitle = vec![json!({"text":"Song"}), json!({"text":" • "})];
                    subtitle.extend_from_slice(&catalog);
                    let queued = search(&subtitle);
                    for watch_mask in 0..1 << count {
                        let mut playback = runs(watch_mask, "watch");
                        playback.extend([
                            json!({"text":" • "}),
                            run(labels[0], "MPREalbum", "album"),
                            json!({"text":" • 2024"}),
                        ]);
                        let mut issued = watch(&playback);
                        // The oracle knows the original slot of every input endpoint.
                        for i in 0..labels.len() {
                            if watch_mask & (1 << i) == 0 {
                                playback[2 * i] = catalog[2 * i].clone();
                            }
                        }
                        let expected: Vec<_> = playback
                            .iter()
                            .flat_map(|run| {
                                let label = run["text"].as_str().unwrap();
                                let endpoint = &run["navigationEndpoint"]["browseEndpoint"];
                                let target = endpoint["browseId"].as_str().map(|id| {
                                    let mut link = BrowseLink::new(id, label);
                                    link.params = endpoint["params"].as_str().map(str::to_owned);
                                    link
                                });
                                label.bytes().map(move |byte| (byte, target.clone()))
                            })
                            .collect();
                        let primary = issued
                            .details
                            .artist_id
                            .clone()
                            .or_else(|| queued.details.artist_id.clone());
                        retain_artist_links(&mut issued, &queued);
                        assert_eq!(issued.details.artist_id, primary);
                        assert_eq!(
                            destinations(&issued),
                            expected,
                            "{labels:?} queue={queue_mask} watch={watch_mask}"
                        );
                        let merged = issued.details.clone();
                        retain_artist_links(&mut issued, &queued);
                        assert_eq!(issued.details, merged);
                    }
                }
            }
        }
    }

    #[test]
    fn ambiguous_equal_names_keep_the_explicit_run_and_leave_the_other_plain() {
        let plain = |label| json!({"text":label});
        let queued = search(&[
            run("Alex", "UCA", "a"),
            plain(" & "),
            run("Alex", "UCB", "b"),
        ]);
        let mut issued = watch(&[run("Alex", "UCB", "watch"), plain(" & "), plain("Alex")]);
        let explicit = destinations(&issued);
        retain_artist_links(&mut issued, &queued);
        assert_eq!(destinations(&issued), explicit);

        let mut issued = watch(&[
            plain("Alex"),
            plain(", "),
            plain("Alex"),
            plain(" & "),
            run("Alex", "UCthird", "watch"),
        ]);
        let explicit = destinations(&issued);
        retain_artist_links(&mut issued, &queued);
        assert_eq!(destinations(&issued), explicit);
    }
    #[test]
    fn grouped_and_reordered_credits_keep_their_display_order() {
        let plain = |label| json!({"text":label});
        let queued = search(&[run("AB", "UCab", "a"), plain(" & "), run("A", "UCa", "b")]);
        let restored = serde_json::from_value(serde_json::to_value(&queued).unwrap()).unwrap();
        for (runs, ids) in [
            (vec![plain("AB & A")], ["UCab", "UCa"]),
            (vec![plain("A"), plain(" & "), plain("AB")], ["UCa", "UCab"]),
        ] {
            let mut issued = watch(&runs);
            retain_artist_links(&mut issued, &restored);
            assert_eq!(
                issued
                    .visible_runs()
                    .iter()
                    .filter_map(crate::catalog::CreditRun::link)
                    .map(|link| link.id.as_str())
                    .collect::<Vec<_>>(),
                ids
            );
            let first = issued.details.clone();
            retain_artist_links(&mut issued, &restored);
            assert_eq!(issued.details, first);
        }
    }
    #[test]
    fn a_restored_credit_with_one_link_for_two_names_cannot_locate_it() {
        let plain = |label| json!({"text":label});
        let line = [
            plain("Alex"),
            plain(" & "),
            run("Alex", "UCsecond", "watch"),
        ];
        let mut old = watch(&line);
        old.artist = "Alex & Alex".into();
        let mut legacy = serde_json::to_value(&old).unwrap();
        legacy["details"].as_object_mut().unwrap().remove("credits");
        let restored = serde_json::from_value(legacy).unwrap();
        let blank = [plain("Alex"), plain(" & "), plain("Alex")];
        let mut refresh = watch(&blank);
        retain_artist_links(&mut refresh, &restored);
        assert!(refresh.visible_runs().iter().all(|r| r.link().is_none()));
        retain_artist_links(&mut refresh, &old);
        assert_eq!(destinations(&refresh), destinations(&old));

        let same_channel = search(&[
            run("Alex", "UCA", "one"),
            plain(" & "),
            run("Alex", "UCA", "two"),
        ]);
        let mut refresh = watch(&[run("Alex", "UCA", "watch"), plain(" & "), plain("Alex")]);
        retain_artist_links(&mut refresh, &same_channel);
        assert_eq!(
            refresh
                .visible_runs()
                .iter()
                .filter_map(crate::catalog::CreditRun::link)
                .map(|link| link.params.as_deref())
                .collect::<Vec<_>>(),
            [Some("watch"), Some("two")]
        );
    }
    #[test]
    fn secondary_fields_do_not_link_the_visible_credit_even_after_restore() {
        let parse = |visible, secondary| {
            let crate::catalog::Item::Track(track) = crate::catalog::parse_item(&json!({
                "musicResponsiveListItemRenderer":{"title":{"simpleText":"Song"},"playlistItemData":{"videoId":"abcdefghijk"},
                    "subtitle":{"runs":[visible]}, "secondTitle":{"runs":[secondary]}}
            })).unwrap() else {panic!("expected track")};
            track
        };
        let target = run("Alex", "UCAlex", "browse");
        let plain = json!({"text":"Alex"});
        let found = parse(target.clone(), plain.clone());
        let hidden = parse(plain.clone(), target);
        assert_eq!(hidden.details.artist_id.as_deref(), Some("UCAlex"));
        let save = |track: &Track| serde_json::to_value(track).unwrap();
        let legacy = |track: &Track| {
            let mut data = save(track);
            data["details"].as_object_mut().unwrap().remove("credits");
            data
        };
        assert_eq!(legacy(&found), legacy(&hidden));
        for (entry, id) in [
            (found.clone(), Some("UCAlex")),
            (
                serde_json::from_value(save(&found)).unwrap(),
                Some("UCAlex"),
            ),
            (hidden.clone(), None),
            (serde_json::from_value(save(&hidden)).unwrap(), None),
            (serde_json::from_value(legacy(&found)).unwrap(), None),
        ] {
            assert_eq!(entry.visible_runs()[0].link().map(|l| l.id.as_str()), id);
            let mut issued = watch(&[
                plain.clone(),
                json!({"text":" • "}),
                run("Alex", "MPREdisc", "album"),
            ]);
            retain_artist_links(&mut issued, &entry);
            let line = issued.visible_runs();
            assert_eq!(line[0].link().map(|l| l.id.as_str()), id);
            assert_eq!(line.last().unwrap().link().unwrap().id, "MPREdisc");
        }
    }

    #[test]
    fn separate_columns_keep_the_second_artist_and_same_named_album() {
        let col =
            |runs| json!({"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":runs}}});
        let crate::catalog::Item::Track(track) = crate::catalog::parse_item(&json!({"musicResponsiveListItemRenderer":{
            "playlistItemData":{"videoId":"abcdefghijk"},"flexColumns":[col(json!([{"text":"Song"}])),
            col(json!([{"text":"Alex"},{"text":" & "},run("Alex","UCsecond","two")])),col(json!([run("Alex","MPREdisc","album")]))]
        }})).unwrap() else {panic!("expected track")};
        let expected = watch(&[
            json!({"text":"Alex"}),
            json!({"text":" & "}),
            run("Alex", "UCsecond", "two"),
            json!({"text":" • "}),
            run("Alex", "MPREdisc", "album"),
        ]);
        assert_eq!(destinations(&track), destinations(&expected));
        let restored = serde_json::from_value(serde_json::to_value(&track).unwrap()).unwrap();
        for entry in [track, restored] {
            let mut issued = watch(&[
                json!({"text":"Alex & Alex"}),
                json!({"text":" • "}),
                run("Alex", "MPREdisc", "album"),
            ]);
            retain_artist_links(&mut issued, &entry);
            assert_eq!(destinations(&issued), destinations(&expected));
        }
    }

    #[test]
    fn a_watch_response_without_a_byline_keeps_the_queued_credit() {
        let queued = search(&[
            run("Alex", "UCA", "a"),
            json!({"text":" & "}),
            run("Alex", "UCB", "b"),
        ]);
        let mut issued = watch(&[]);
        retain_artist_links(&mut issued, &queued);
        assert_eq!(issued.artist_runs(), queued.artist_runs());
        let restored: Track =
            serde_json::from_value(serde_json::to_value(&issued).unwrap()).unwrap();
        assert_eq!(restored.artist_runs(), queued.artist_runs());
    }

    #[test]
    fn saved_credit_rejects_invalid_destinations() {
        for credit in [
            json!({"id":"MPREalbum","title":"Alex"}),
            json!({"id":"UCbad/id","title":"Alex"}),
            json!({"id":"UCA","title":"Alex","params":"bad%"}),
            json!(17),
        ] {
            assert!(serde_json::from_value::<Track>(json!({"id":"abcdefghijk","title":"Song","artist":"Alex","details":{"credits":[credit]}})).is_err());
        }
    }
}

#[cfg(all(test, unix))]
mod queue_prefetch {
    use super::{is_disliked, prefetch_queue_source};
    use crate::{
        app::sync::tests::page,
        auth::Session,
        catalog::{Continuation, Rating},
        library::{Queue, Repeat},
        queue_source::{PageRequest, Worker},
    };
    use std::{
        collections::{HashMap, VecDeque},
        sync::{Arc, mpsc},
        time::Duration,
    };

    #[test]
    fn prefetch_crosses_a_playlist_boundary_before_the_disliked_tail_ends() {
        let session: Arc<Session> = serde_json::from_value(serde_json::json!({
            "cookie": "SAPISID=synthetic",
            "playback_cookie": "# Netscape HTTP Cookie File
        ",
            "authuser": "0",
            "data_sync_id": "synthetic-user||",
            "client_version": "test"
        }))
        .unwrap();

        let mut first = page(5, false);
        first.continuation = Some(
            Continuation::from_response("tail", &serde_json::json!({}), Some(session.clone()))
                .unwrap(),
        );
        let mut ratings = HashMap::new();
        for (index, item) in first.shelves[0].items.iter_mut().enumerate().skip(1) {
            let track = item.track_mut().expect("Expected a song");
            if index % 2 == 0 {
                ratings.insert(track.id.clone(), Rating::Dislike);
            } else {
                track.details.rating = Some(Rating::Dislike);
            }
        }
        let mut second = page(6, false);
        let next = second.shelves[0].items.pop().unwrap();
        second.shelves[0].items = vec![next];
        let (requested, requests) = mpsc::channel();
        let (mut source, events) = Worker::with_page_loader(move || {
            requested.send(()).unwrap();
            Ok(second.clone())
        });
        let mut queue = Queue::default();
        source.replace_queue(
            &mut queue,
            &first,
            0,
            PageRequest::Collection("VLPLfixture".into()),
            Some(session.clone()),
        );
        assert!(queue.incomplete);
        let skip = |track: &crate::catalog::Track| is_disliked(&ratings, track);
        assert_eq!(queue.next_index(Repeat::Off, true, skip), None);

        prefetch_queue_source(&mut queue, &mut source, &ratings, Some(&session)).unwrap();
        requests
            .recv_timeout(Duration::from_secs(2))
            .expect("prefetch must request the next page before the track ends");
        assert!(
            source
                .apply(events.recv_blocking().unwrap(), &mut queue, Some(&session))
                .unwrap()
        );
        assert_eq!(queue.index, Some(0));
        assert!(queue.advance_with_autoplay(Repeat::Off, true, false, &mut VecDeque::new(), skip,));
        assert_eq!(queue.current().unwrap().id, "00000000005");
        assert!(!queue.incomplete);
    }
}

#[cfg(test)]
mod queue_presses {
    use super::{PlaybackJob, PlaybackQuery, PlaybackResult, QueuePresses};
    use crate::{auth::Session, catalog::PlaylistTarget, queue_source::tests::watch};
    use std::{
        sync::{Arc, Mutex, mpsc},
        thread,
    };

    fn session() -> Arc<Session> {
        serde_json::from_value(serde_json::json!({
            "cookie": "SAPISID=synthetic",
            "playback_cookie": "# Netscape HTTP Cookie File\n",
            "authuser": "0",
            "data_sync_id": "synthetic-user||",
            "client_version": "test"
        }))
        .unwrap()
    }

    fn play(session: Option<&Arc<Session>>) -> PlaybackJob {
        let playlist = PlaylistTarget::from_navigation(&serde_json::json!({
            "watchPlaylistEndpoint": {"playlistId": "PLsynthetic"}
        }))
        .unwrap();
        PlaybackJob {
            id: 1,
            account_revision: 0,
            query: PlaybackQuery::Playlist(Arc::new(playlist)),
            session: session.cloned(),
        }
    }

    /// Reports each fetch and answers it with what the test sends.
    fn presses() -> (
        Arc<QueuePresses>,
        mpsc::Receiver<Option<Arc<Session>>>,
        mpsc::Sender<bool>,
    ) {
        let (fetched, fetches) = mpsc::channel();
        let (answer, answers) = mpsc::channel();
        let answers = Mutex::new(answers);
        let presses = Arc::new(QueuePresses {
            fetch: Box::new(move |job| {
                fetched.send(job.session.clone()).unwrap();
                let found = answers.lock().unwrap().recv().unwrap();
                job.watch_result(if found {
                    Ok(watch(&["song0000001"], None, None))
                } else {
                    Err(anyhow::anyhow!("synthetic"))
                })
            }),
            latest: Mutex::default(),
        });
        (presses, fetches, answer)
    }

    fn wait_until(done: impl Fn() -> bool) {
        while !done() {
            thread::yield_now();
        }
    }

    #[test]
    fn a_click_reuses_its_press_only_under_the_same_session() {
        let (expired, renewed) = (session(), session());
        let (presses, fetches, answer) = presses();
        for _ in 0..3 {
            answer.send(true).unwrap();
        }

        presses.press(play(Some(&expired)));
        presses.fetch(play(Some(&expired)));
        assert_eq!(fetches.try_iter().count(), 1);

        presses.press(play(Some(&expired)));
        fetches.recv().unwrap();
        presses.fetch(play(Some(&renewed)));
        let refetched: Vec<_> = fetches.try_iter().flatten().collect();
        assert!(matches!(refetched.as_slice(), [session] if Arc::ptr_eq(session, &renewed)));
    }

    #[test]
    fn a_click_plays_the_queue_fetched_while_the_pointer_rested() {
        let (presses, fetches, answer) = presses();
        answer.send(true).unwrap();

        let queue = presses.rest(play(None));
        assert_eq!(queue.recv_blocking().as_deref(), Ok("song0000001"));
        // Its stream is being looked up by now, so the press has nothing left to start.
        assert_eq!(presses.press(play(None)), None);
        assert!(matches!(
            presses.fetch(play(None)),
            PlaybackResult::Watch { result: Ok(_), .. }
        ));
        assert_eq!(fetches.try_iter().count(), 1);

        // A queue plays once. Shuffle must not start in the same order twice.
        answer.send(true).unwrap();
        presses.fetch(play(None));
        assert_eq!(fetches.try_iter().count(), 1);
    }

    #[test]
    fn a_press_looks_up_the_song_the_pointer_left_too_soon_to_look_up() {
        let (presses, _fetches, answer) = presses();
        answer.send(true).unwrap();
        let queue = presses.rest(play(None));
        wait_until(|| !queue.is_empty());
        assert_eq!(presses.press(play(None)).as_deref(), Some("song0000001"));
    }

    #[test]
    fn a_click_asks_again_after_a_fetch_that_failed_or_went_stale() {
        let (presses, fetches, answer) = presses();
        answer.send(false).unwrap();
        presses.rest(play(None));
        wait_until(|| presses.latest().is_none());
        answer.send(true).unwrap();
        assert!(matches!(
            presses.fetch(play(None)),
            PlaybackResult::Watch { result: Ok(_), .. }
        ));
        assert_eq!(fetches.try_iter().count(), 2);

        answer.send(true).unwrap();
        let _ = presses.rest(play(None)).recv_blocking();
        presses.latest().take();
        answer.send(true).unwrap();
        presses.fetch(play(None));
        assert_eq!(fetches.try_iter().count(), 2);
    }
}
