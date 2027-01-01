//! Local persistence, likes, and saved collections.

use super::*;

/// Automatic advances pass over disliked songs. Guests cannot dislike, and
/// account changes clear both rating sources.
pub(super) fn is_disliked(ratings: &HashMap<String, Rating>, track: &Track) -> bool {
    ratings.get(&track.id).copied().or(track.details.rating) == Some(Rating::Dislike)
}

impl Music {
    pub(super) fn set_rating(&mut self, id: &str, rating: Option<Rating>) {
        if let Some(rating) = rating {
            self.ratings.insert(id.into(), rating);
        } else {
            self.ratings.remove(id);
        }
        self.apply_ratings(|current, _| current == id);
    }

    pub(super) fn overlay_ratings(&mut self) {
        if !self.sync.rating_edits.is_empty() {
            self.apply_ratings(|id, sync| sync.rating_edits.contains_key(id));
        }
    }

    pub(super) fn overlay_ratings_from(&mut self, first_shelf: usize) {
        if self.sync.rating_edits.is_empty() {
            return;
        }
        let sync = &self.sync;
        let ratings = &self.ratings;
        for track in self
            .page
            .shelves
            .iter_mut()
            .skip(first_shelf)
            .flat_map(|shelf| &mut shelf.items)
            .filter_map(|item| match item {
                Item::Track(track) if sync.rating_edits.contains_key(&track.id) => Some(track),
                _ => None,
            })
        {
            Arc::make_mut(track).details.rating = ratings.get(&track.id).copied();
        }
    }

    fn apply_ratings(&mut self, matches: impl Fn(&str, &sync::SyncState) -> bool) {
        let sync = &self.sync;
        let ratings = &self.ratings;
        let matches = |track: &Track| matches(&track.id, sync);
        let rating = |track: &Track| ratings.get(&track.id).copied();
        self.library.queue.update_tracks(
            |track| matches(track) && track.details.rating != rating(track),
            |track| track.details.rating = rating(track),
        );
        for track in self
            .page
            .shelves
            .iter_mut()
            .flat_map(|shelf| &mut shelf.items)
            .filter_map(|item| match item {
                Item::Track(track) if matches(track) => Some(track),
                _ => None,
            })
        {
            Arc::make_mut(track).details.rating = rating(track);
        }
    }

    pub(in crate::app) fn save(&mut self) {
        self.shuffle_checkpoint = None;
        if let Some(store) = &self.store {
            store.save(&self.library);
        }
    }

    pub(in crate::app) fn save_shuffle_after(&mut self, delay: Duration, cx: &mut Context<Self>) {
        // Sharing the queue with the writer would make the next shuffle copy every row.
        if self.store.is_some() {
            self.shuffle_checkpoint = Some(cx.spawn(async move |view, cx| {
                cx.background_executor().timer(delay).await;
                let _ = view.update(cx, |view, _| view.save());
            }));
        }
    }

    pub(in crate::app) fn save_after_input(&mut self) {
        self.shuffle_checkpoint = None;
        if let Some(store) = &self.store {
            store.save_after_input(&self.library);
        }
    }

    pub(in crate::app) fn save_preferences(&mut self) {
        if let Some(store) = &self.store {
            store.save_preferences(&self.library);
        }
    }

    pub(in crate::app) fn save_controls_after_input(&self) {
        if let Some(store) = &self.store {
            store.save_controls_after_input(&self.library);
        }
    }

    pub(in crate::app) fn is_liked(&self, track: &Track) -> bool {
        if self.account.is_some() {
            self.ratings
                .get(&track.id)
                .copied()
                .or(track.details.rating)
                == Some(Rating::Like)
        } else {
            self.library.liked.contains(&track.id)
        }
    }

    pub(in crate::app) fn toggle_like(&mut self, track: &Track, cx: &mut Context<Self>) {
        if self.account.is_some() {
            let rating = if self.is_liked(track) {
                Rating::Indifferent
            } else {
                Rating::Like
            };
            self.mutate(
                Mutation::RateSong {
                    track: track.clone(),
                    rating,
                },
                cx,
            );
            return;
        }
        self.toggle_guest_like(track);
        if self.library.liked.contains(&track.id) {
            self.load_lengths([track], cx);
        }
        self.finish_guest_edit(None, cx);
    }

    /// The player bar's Dislike and its keyboard shortcut.
    pub(in crate::app) fn dislike_playing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(track) = self.library.queue.current().cloned() else {
            return;
        };
        if self.account.is_none() {
            self.open_overlay(Overlay::SignInPrompt(SignInPrompt::Dislike), window, cx);
            return;
        }
        self.toggle_dislike(&track, window, cx);
    }

    pub(in crate::app) fn toggle_dislike(
        &mut self,
        track: &Track,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Guests are asked to sign in, as on the web.
        if self.account.is_none() {
            self.open_sign_in_prompt(SignInPrompt::Dislike, window, cx);
            return;
        }
        let rating = if is_disliked(&self.ratings, track) {
            Rating::Indifferent
        } else {
            Rating::Dislike
        };
        self.mutate(
            Mutation::RateSong {
                track: track.clone(),
                rating,
            },
            cx,
        );
    }

    pub(in crate::app) fn save_collection(
        &mut self,
        collection: Collection,
        cx: &mut Context<Self>,
    ) {
        if self.account.is_some() {
            let save = !self.is_saved(&collection);
            self.mutate(Mutation::CollectionLibrary { collection, save }, cx);
            return;
        }
        let saved = self.library.toggle_saved(collection);
        if matches!(self.route, Route::Saved | Route::Library(_)) {
            self.refresh_local();
        }
        self.finish_guest_edit(Some(saved), cx);
    }

    fn finish_guest_edit(&mut self, collection_saved: Option<bool>, cx: &mut Context<Self>) {
        self.library_changed();
        self.save();
        if self.store.is_none() {
            self.show_toast("Library changes are temporary", cx);
        } else if let Some(saved) = collection_saved {
            self.show_library_toast(saved, cx);
        }
        cx.notify();
    }

    /// YouTube Music confirms library saves with a toast, not a lasting message.
    pub(in crate::app) fn show_library_toast(&mut self, saved: bool, cx: &mut Context<Self>) {
        self.show_toast(
            if saved {
                "Saved to library"
            } else {
                "Removed from library"
            },
            cx,
        );
    }

    pub(in crate::app) fn is_saved(&self, collection: &Collection) -> bool {
        if self.account.is_none() {
            return self.library.saved.iter().any(|c| c.id == collection.id);
        }
        // Search and the player page offer collections over a Library page that doesn't list them.
        collection.details.saved.unwrap_or_else(|| {
            self.route.lists_saved_collections()
                && self
                    .page
                    .shelves
                    .iter()
                    .flat_map(|shelf| &shelf.items)
                    .any(|item| item.id() == collection.id)
        })
    }
}
