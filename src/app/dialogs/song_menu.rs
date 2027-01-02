//! Which actions a song's menu offers, in music.youtube.com's order.

use super::*;

/// One row of a song menu. The web also lists Download, and Remove from playlist
/// for a mix; the app can't do those, so it leaves them out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum SongAction {
    Episode,
    Chapters,
    ResetProgress,
    Show,
    Mix,
    PlayNext,
    AddToQueue,
    Library,
    Like,
    SaveToPlaylist,
    RemoveFromPlaylist,
    MoveUp,
    MoveDown,
    RemoveFromQueue,
    DismissQueue,
    RemoveFromHistory,
    Album,
    Artist,
    Credits,
    CaptionTracks,
    Share,
    Report,
    SleepTimer,
    StatsForNerds,
}

/// Where the menu opened, beyond the song itself.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::app) struct MenuPlace<'a> {
    pub signed_in: bool,
    /// A row of the page, such as an album track or a search result, rather
    /// than the player bar, Up next or a search suggestion.
    pub page_row: bool,
    /// A card in a carousel shelf (such as a video card), which has no inline
    /// thumbs-up button and keeps "Add to liked songs" in its menu.
    pub card: bool,
    /// The song is this entry of the queue: Up next, or the player bar.
    pub queued: bool,
    /// The song is the queue's current one, so its menu also controls playback.
    pub current: bool,
    /// The player bar's or player page's menu, which also shows the player's state.
    pub player: bool,
    /// A row of a playlist the account can edit, and which ways it can move.
    pub editable: bool,
    pub move_up: bool,
    pub move_down: bool,
    /// Whether a podcast episode has saved or current playback progress to clear.
    pub has_progress: bool,
    /// Whether the currently playing video offers multiple caption tracks.
    pub has_caption_tracks: bool,
    /// The current browse page's id, so menus skip links back to the same page.
    pub current_page: Option<&'a str>,
}

pub(in crate::app) fn song_actions(track: &Track, place: MenuPlace<'_>) -> Vec<SongAction> {
    use SongAction::*;
    let details = &track.details;
    // A greyed-out song offers only edits that its playlist's owner can make.
    let playable = |available, action| (!details.unavailable && available).then_some(action);
    let editable =
        place.signed_in && place.page_row && place.editable && details.set_video_id.is_some();
    let episode = details.episode.as_ref();
    let on_episode_page =
        place.current_page.and_then(|id| id.strip_prefix("MPED")) == Some(track.id.as_str());
    let on_show_page = place.current_page.is_some_and(|id| id.starts_with("MPSP"));
    let inline_like_row = place.page_row
        && !place.card
        && place
            .current_page
            .is_some_and(|id| id.starts_with("UC") || id.starts_with("VL"));
    let show = episode
        .and_then(|episode| episode.show_id.as_deref())
        .is_some_and(|id| place.current_page != Some(id));
    let album = details
        .album_id
        .as_deref()
        .is_some_and(|id| place.current_page != Some(id));
    let artist = details
        .artist_id
        .as_deref()
        .is_some_and(|id| place.current_page != Some(id));
    // Album rows offer Save to library where search rows and the player offer
    // Add to liked songs. A guest's Save to library asks them to sign in.
    let library = if place.signed_in {
        details.add_library.is_some() || details.remove_library.is_some()
    } else {
        place.page_row && details.in_library.is_some()
    };
    [
        playable(
            episode.is_some() && !on_episode_page && !on_show_page,
            Episode,
        ),
        playable(
            episode.is_some_and(|episode| !episode.chapters.is_empty()),
            Chapters,
        ),
        playable(episode.is_some() && place.has_progress, ResetProgress),
        playable(episode.is_none(), Mix),
        playable(true, PlayNext),
        playable(true, AddToQueue),
        playable(library, Library),
        playable(
            episode.is_none()
                && !inline_like_row
                && (!place.page_row || details.in_library.is_none()),
            Like,
        ),
        playable(true, SaveToPlaylist),
        editable.then_some(RemoveFromPlaylist),
        (editable && place.move_up).then_some(MoveUp),
        (editable && place.move_down).then_some(MoveDown),
        playable(place.queued, RemoveFromQueue),
        playable(place.player, DismissQueue),
        playable(
            place.signed_in && details.remove_history.is_some(),
            RemoveFromHistory,
        ),
        playable(show, Show),
        playable(album, Album),
        playable(artist, Artist),
        (!details.unavailable && track.credits_id().is_some()).then_some(Credits),
        (place.current && place.player && place.has_caption_tracks).then_some(CaptionTracks),
        playable(true, Share),
        playable(place.queued || place.player, Report),
        place.current.then_some(SleepTimer),
        (place.current && place.player).then_some(StatsForNerds),
    ]
    .into_iter()
    .flatten()
    .collect()
}

impl SongAction {
    fn presentation(self, track: &Track, liked: bool) -> (&'static str, &'static str) {
        match self {
            Self::Episode => ("menu-episode", "Episode details"),
            Self::Chapters => ("menu-chapters", "Chapters"),
            Self::ResetProgress => ("menu-reset-progress", "Reset progress"),
            Self::Show => ("menu-show", "Go to podcast"),
            Self::Mix => ("menu-radio", "Start mix"),
            Self::PlayNext => ("menu-next", "Play next"),
            Self::AddToQueue => ("menu-enqueue", "Add to queue"),
            Self::Library if track.details.in_library == Some(true) => {
                ("menu-library", "Remove from library")
            }
            Self::Library => ("menu-library", "Save to library"),
            Self::Like if liked => ("menu-like", "Remove from liked songs"),
            Self::Like => ("menu-like", "Add to liked songs"),
            Self::SaveToPlaylist => ("menu-playlist", "Save to playlist"),
            Self::RemoveFromPlaylist => ("menu-remove-occurrence", "Remove from playlist"),
            Self::MoveUp => ("menu-move-up", "Move up"),
            Self::MoveDown => ("menu-move-down", "Move down"),
            Self::RemoveFromQueue => ("menu-remove-queue", "Remove from queue"),
            Self::DismissQueue => ("menu-remove-queue", "Dismiss queue"),
            Self::RemoveFromHistory => ("menu-history", "Remove from history"),
            Self::Album => ("menu-album", "Go to album"),
            Self::Artist if track.details.episode.is_some() => ("menu-artist", "Go to creator"),
            Self::Artist => ("menu-artist", "Go to artist"),
            Self::Credits => ("menu-credits", "View song credits"),
            Self::CaptionTracks => ("menu-captions", "Caption track"),
            Self::Share => ("menu-share", "Share"),
            Self::Report => ("menu-report", "Report"),
            Self::SleepTimer => ("menu-sleep", "Sleep timer"),
            Self::StatsForNerds => ("menu-stats", "Stats for nerds"),
        }
    }
}

struct PlaylistMenuRow {
    id: String,
    // None is an unavailable move. Some(None) moves the row to the end.
    moves: [Option<Option<String>>; 2],
}

// Keep the displayed track and playlist occurrences stable until a menu item is chosen.
struct SongMenu {
    track: Track,
    playlist: Option<PlaylistMenuRow>,
    queued: Option<QueueMenuEntry>,
}

impl SongMenu {
    /// The page `action` opens.
    fn route(&self, action: SongAction) -> Option<Route> {
        let details = &self.track.details;
        let (id, title) = match action {
            SongAction::Episode => (
                Some(format!("MPED{}", self.track.id)),
                self.track.title.as_str(),
            ),
            SongAction::Show => (
                details
                    .episode
                    .as_ref()
                    .and_then(|episode| episode.show_id.clone()),
                self.track.artist.as_str(),
            ),
            SongAction::Album => (details.album_id.clone(), "Album"),
            SongAction::Artist => (details.artist_id.clone(), "Artist"),
            _ => return None,
        };
        Some(Route::Browse(BrowseLink::new(
            id.unwrap_or_default(),
            title,
        )))
    }

    fn choose(
        &self,
        action: SongAction,
        view: &mut Music,
        window: &mut Window,
        cx: &mut Context<Music>,
    ) {
        use SongAction::*;
        let track = &self.track;
        let details = &track.details;
        match action {
            Episode | Show | Album | Artist => {
                if let Some(route) = self.route(action) {
                    view.navigate(route, cx);
                }
            }
            Chapters => view.open_overlay(Overlay::Chapters(Box::new(track.clone())), window, cx),
            ResetProgress => view.reset_episode_progress(track, cx),
            Mix => view.play_track(track.mix(), cx),
            PlayNext => {
                let kind = if track.details.episode.is_some() {
                    "Episode"
                } else {
                    "Song"
                };
                view.add_to_queue(QueuePlace::Next, vec![track.clone()], cx);
                view.show_toast(format!("{kind} will play next"), cx);
            }
            AddToQueue => view.enqueue(track.clone(), cx),
            Library if view.account.is_none() => {
                view.open_sign_in_prompt(SignInPrompt::SaveToLibrary, window, cx)
            }
            SaveToPlaylist if view.account.is_none() => {
                view.open_sign_in_prompt(SignInPrompt::SaveToPlaylist, window, cx)
            }
            Library => {
                view.mutate(
                    Mutation::SongLibrary {
                        track: track.clone(),
                        save: details.in_library != Some(true),
                    },
                    cx,
                );
            }
            Like => view.toggle_like(track, cx),
            SaveToPlaylist => view.playlist_picker(vec![track.clone()], window, cx),
            RemoveFromPlaylist | MoveUp | MoveDown => {
                let Some(playlist) = &self.playlist else {
                    return;
                };
                let id = playlist.id.clone();
                let Some(entry) = PlaylistEntry::of(track) else {
                    return;
                };
                let mutation = if action == RemoveFromPlaylist {
                    Mutation::RemoveFromPlaylist {
                        id,
                        entries: vec![entry],
                    }
                } else {
                    let Some(before) = &playlist.moves[usize::from(action == MoveDown)] else {
                        return;
                    };
                    Mutation::MoveInPlaylist {
                        id,
                        set_video_id: entry.set_video_id,
                        before: before.clone(),
                    }
                };
                view.mutate(mutation, cx);
            }
            RemoveFromQueue => {
                if let Some(queued) = &self.queued
                    && queued.is_current(view, track)
                {
                    match queued {
                        QueueMenuEntry::Queued { index, .. } => view.remove_queue_track(*index, cx),
                        QueueMenuEntry::Autoplay => view.remove_recommendation(&track.id, cx),
                    }
                }
            }
            DismissQueue => view.dismiss_queue_with_undo(cx),
            RemoveFromHistory => {
                view.mutate(
                    Mutation::RemoveHistory {
                        token: details.remove_history.clone().unwrap_or_default(),
                    },
                    cx,
                );
            }
            Credits => view.show_song_text(
                TextQuery::Credits(track.credits_id().unwrap_or_default()),
                window,
                cx,
            ),
            CaptionTracks => view.open_overlay(Overlay::CaptionTracks, window, cx),
            Share => view.share_track(track, window, cx),
            Report if view.account.is_none() => {
                view.open_sign_in_prompt(SignInPrompt::Report, window, cx)
            }
            // YouTube takes reports only through its own form.
            Report => cx.open_url(&format!("https://music.youtube.com/watch?v={}", track.id)),
            SleepTimer => {
                view.open_overlay(Overlay::Settings, window, cx);
                view.settings_section = SettingsSection::Playback;
                view.settings_listed = false;
            }
            StatsForNerds => view.toggle_stats(cx),
        }
    }
}

fn merge_current_track_account_state(track: &mut Track, current: &Track) {
    if current.details.rating.is_some() {
        track.details.rating = current.details.rating;
    }
    if current.details.in_library.is_some()
        || current.details.add_library.is_some()
        || current.details.remove_library.is_some()
    {
        track.details.in_library = current.details.in_library;
        track.details.add_library = current.details.add_library.clone();
        track.details.remove_library = current.details.remove_library.clone();
    }
}

impl Music {
    pub(super) fn song_menu_actions(
        &self,
        track: &Track,
        index: Option<usize>,
        queue_entry: Option<&QueueMenuEntry>,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let mut track = track.clone();
        let signed_in = self.account.is_some();
        if signed_in
            && let Some(current) = self
                .library
                .queue
                .current()
                .filter(|current| current.id == track.id)
        {
            merge_current_track_account_state(&mut track, current);
        }
        let queued = queue_entry
            .filter(|entry| entry.is_current(self, &track))
            .cloned();
        let current_page = self.route.collection_browse_id(signed_in);
        let playlist = match (current_page, index) {
            (Some(id), Some(index)) if self.page.editable => Some(PlaylistMenuRow {
                id: id.to_owned(),
                moves: playlist_move_targets(
                    &self
                        .rows
                        .shelf_items(&self.page.shelves)
                        .collect::<Vec<_>>(),
                    index,
                    self.page.continuation.is_some(),
                )
                .map(|target| target.map(|before| before.map(str::to_owned))),
            }),
            _ => None,
        };
        let card = index.is_some_and(|mut remaining| {
            for shelf in &self.page.shelves {
                if remaining < shelf.items.len() {
                    return matches!(
                        shelf.layout,
                        ShelfLayout::Videos | ShelfLayout::Cards | ShelfLayout::SmallCards
                    );
                }
                remaining -= shelf.items.len();
            }
            false
        });
        let has_progress = track.details.episode.is_some()
            && (self.library.positions.get(&self.listening_scope(), &track) > 0.
                || (self
                    .library
                    .queue
                    .current()
                    .is_some_and(|current| current.id == track.id)
                    && self.seek_position() >= 1.));
        let actions = song_actions(
            &track,
            MenuPlace {
                signed_in,
                page_row: index.is_some(),
                card,
                current: matches!(
                    queued,
                    Some(QueueMenuEntry::Queued { index, .. })
                        if Some(index) == self.library.queue.index
                ),
                queued: queued.is_some(),
                player: matches!(queued, Some(QueueMenuEntry::Queued { player: true, .. })),
                editable: playlist.is_some(),
                move_up: playlist.as_ref().is_some_and(|row| row.moves[0].is_some()),
                move_down: playlist.as_ref().is_some_and(|row| row.moves[1].is_some()),
                has_progress,
                has_caption_tracks: self.has_caption_choices(),
                current_page,
            },
        );
        let liked = actions.contains(&SongAction::Like) && self.is_liked(&track);
        let menu = Rc::new(SongMenu {
            track,
            playlist,
            queued,
        });
        actions
            .into_iter()
            .map(|action| {
                let (id, label) = action.presentation(&menu.track, liked);
                let route = menu.route(action);
                let track = menu.track.clone();
                let menu = menu.clone();
                let item = self.menu_action(id, label, cx, move |view, window, cx| {
                    menu.choose(action, view, window, cx)
                });
                match (action, route) {
                    (SongAction::Mix, _) => div()
                        .play_press(Some(&track), cx)
                        .child(item)
                        .into_any_element(),
                    (_, Some(route)) => div().page_link(route, cx).child(item).into_any_element(),
                    (_, None) => item,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{MenuPlace, SongAction::*, merge_current_track_account_state, song_actions};
    use crate::catalog::{Rating, Track};

    fn song(id: &str) -> Track {
        Track {
            id: id.into(),
            title: String::new(),
            artist: String::new(),
            album: None,
            duration: None,
            thumbnail: None,
            details: Default::default(),
        }
    }

    /// Each expectation is the menu the signed-out web showed for the same
    /// kind of row, minus Download.
    #[test]
    fn guest_menus_follow_the_webs_order() {
        let mut levitating = song("TUVcZfQe-Kw");
        levitating.details.artist_id = Some("UCartist".into());
        // Up next.
        assert_eq!(
            song_actions(
                &levitating,
                MenuPlace {
                    queued: true,
                    ..Default::default()
                }
            ),
            [
                Mix,
                PlayNext,
                AddToQueue,
                Like,
                SaveToPlaylist,
                RemoveFromQueue,
                Artist,
                Credits,
                Share,
                Report
            ]
        );
        // The web has no sleep timer; the YouTube Music app keeps it in the player's menu.
        let playing = song_actions(
            &levitating,
            MenuPlace {
                current: true,
                queued: true,
                ..Default::default()
            },
        );
        assert_eq!(playing.last(), Some(&SleepTimer));
        // The player bar's menu ends with Report and Stats for nerds, after Share as on the web.
        let player = song_actions(
            &levitating,
            MenuPlace {
                current: true,
                queued: true,
                player: true,
                ..Default::default()
            },
        );
        assert!(player.contains(&DismissQueue));
        assert!(!playing.contains(&DismissQueue));
        assert_eq!(
            player[player.len() - 4..],
            [Share, Report, SleepTimer, StatsForNerds]
        );
        // A Future Nostalgia track on its album page offers its library toggle instead of Like.
        // Played from there, the bar still offers Like.
        let mut track = levitating.clone();
        track.details.in_library = Some(false);
        assert_eq!(
            song_actions(
                &track,
                MenuPlace {
                    queued: true,
                    ..Default::default()
                }
            ),
            [
                Mix,
                PlayNext,
                AddToQueue,
                Like,
                SaveToPlaylist,
                RemoveFromQueue,
                Artist,
                Credits,
                Share,
                Report
            ]
        );
        assert_eq!(
            song_actions(
                &track,
                MenuPlace {
                    page_row: true,
                    ..Default::default()
                }
            ),
            [
                Mix,
                PlayNext,
                AddToQueue,
                Library,
                SaveToPlaylist,
                Artist,
                Credits,
                Share
            ]
        );
        // STAY in search results.
        let mut stay = song("kTJczUoc26U");
        stay.details.album_id = Some("MPREalbum".into());
        stay.details.artist_id = Some("UCartist".into());
        assert_eq!(
            song_actions(
                &stay,
                MenuPlace {
                    page_row: true,
                    ..Default::default()
                }
            ),
            [
                Mix,
                PlayNext,
                AddToQueue,
                Like,
                SaveToPlaylist,
                Album,
                Artist,
                Credits,
                Share
            ]
        );
    }

    #[test]
    fn greyed_out_songs_offer_only_their_playlist_edits() {
        let mut track = song("TUVcZfQe-Kw");
        track.details.unavailable = true;
        track.details.set_video_id = Some("set".into());
        let guest = MenuPlace {
            page_row: true,
            ..MenuPlace::default()
        };
        assert_eq!(song_actions(&track, guest), []);
        let owner = MenuPlace {
            signed_in: true,
            page_row: true,
            editable: true,
            move_up: false,
            move_down: true,
            ..Default::default()
        };
        assert_eq!(song_actions(&track, owner), [RemoveFromPlaylist, MoveDown]);
    }

    #[test]
    fn owned_playlist_rows_keep_their_edits_before_navigation() {
        let mut track = song("TUVcZfQe-Kw");
        track.details.set_video_id = Some("set".into());
        track.details.add_library = Some("add".into());
        track.details.in_library = Some(false);
        track.details.album_id = Some("MPREalbum".into());
        let place = MenuPlace {
            signed_in: true,
            page_row: true,
            editable: true,
            move_up: true,
            move_down: false,
            ..Default::default()
        };
        assert_eq!(
            song_actions(&track, place),
            [
                Mix,
                PlayNext,
                AddToQueue,
                Library,
                SaveToPlaylist,
                RemoveFromPlaylist,
                MoveUp,
                Album,
                Credits,
                Share
            ]
        );
    }

    #[test]
    fn podcast_episode_and_same_page_menus_match_the_web() {
        let mut episode = song("9c1NuAj_vxg");
        episode.details.episode = Some(Box::new(crate::catalog::EpisodeContext {
            show_id: Some("MPSPshow".into()),
            ..Default::default()
        }));
        // Episode detail page: no Episode details, no Like, Go to podcast before Share.
        assert_eq!(
            song_actions(
                &episode,
                MenuPlace {
                    current_page: Some("MPED9c1NuAj_vxg"),
                    ..Default::default()
                }
            ),
            [PlayNext, AddToQueue, SaveToPlaylist, Show, Share]
        );
        // Episode row on its own podcast show page: no Episode details, no Like, no Go to podcast.
        assert_eq!(
            song_actions(
                &episode,
                MenuPlace {
                    page_row: true,
                    current_page: Some("MPSPshow"),
                    ..Default::default()
                }
            ),
            [PlayNext, AddToQueue, SaveToPlaylist, Share]
        );
        // Saved progress adds Reset progress for episodes, never for songs.
        assert_eq!(
            song_actions(
                &episode,
                MenuPlace {
                    page_row: true,
                    has_progress: true,
                    current_page: Some("MPSPshow"),
                    ..Default::default()
                }
            ),
            [ResetProgress, PlayNext, AddToQueue, SaveToPlaylist, Share]
        );
        assert!(
            !song_actions(
                &song("TUVcZfQe-Kw"),
                MenuPlace {
                    has_progress: true,
                    ..Default::default()
                }
            )
            .contains(&ResetProgress)
        );
        // Song on its own artist page omits Like (on row hover) and Go to artist.
        let mut top_song = song("TUVcZfQe-Kw");
        top_song.details.artist_id = Some("UCartist".into());
        top_song.details.album_id = Some("MPREalbum".into());
        assert_eq!(
            song_actions(
                &top_song,
                MenuPlace {
                    page_row: true,
                    current_page: Some("UCartist"),
                    ..Default::default()
                }
            ),
            [
                Mix,
                PlayNext,
                AddToQueue,
                SaveToPlaylist,
                Album,
                Credits,
                Share
            ]
        );
        // Video card on an artist page has no inline thumbs-up, so it keeps Like.
        let video = song("abcdefghijk");
        assert_eq!(
            song_actions(
                &video,
                MenuPlace {
                    page_row: true,
                    card: true,
                    current_page: Some("UCartist"),
                    ..Default::default()
                }
            ),
            [
                Mix,
                PlayNext,
                AddToQueue,
                Like,
                SaveToPlaylist,
                Credits,
                Share
            ]
        );
    }

    #[test]
    fn unloaded_current_track_does_not_wipe_row_library_tokens_or_rating() {
        let mut row = song("TUVcZfQe-Kw");
        row.details.rating = Some(Rating::Like);
        row.details.in_library = Some(false);
        row.details.add_library = Some("add-token".into());

        // Current queue track before watch details arrive has no rating or library tokens.
        let unloaded_current = song("TUVcZfQe-Kw");
        merge_current_track_account_state(&mut row, &unloaded_current);
        assert_eq!(row.details.rating, Some(Rating::Like));
        assert_eq!(row.details.in_library, Some(false));
        assert_eq!(row.details.add_library.as_deref(), Some("add-token"));
        assert!(
            song_actions(
                &row,
                MenuPlace {
                    signed_in: true,
                    page_row: true,
                    current_page: Some("VLLM"),
                    ..Default::default()
                }
            )
            .contains(&Library)
        );

        // Once watch details load on the current track, fresher state overwrites the row.
        let mut loaded_current = song("TUVcZfQe-Kw");
        loaded_current.details.rating = Some(Rating::Dislike);
        loaded_current.details.in_library = Some(true);
        loaded_current.details.remove_library = Some("remove-token".into());
        merge_current_track_account_state(&mut row, &loaded_current);
        assert_eq!(row.details.rating, Some(Rating::Dislike));
        assert_eq!(row.details.in_library, Some(true));
        assert_eq!(row.details.add_library, None);
        assert_eq!(row.details.remove_library.as_deref(), Some("remove-token"));
    }
}
