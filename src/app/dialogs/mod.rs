//! Overlay state, menus/dialogs, and picker/form lifecycle.

pub(in crate::app) mod account;
pub(in crate::app) mod cover;
pub(in crate::app) mod credits;
pub(in crate::app) mod settings;
pub(in crate::app) mod share;
pub(in crate::app) mod shortcuts;
mod song_menu;

use super::playback::queue::CollectionTrackSource;
use super::*;
use crate::account::{HomeCard, playlist_id};
use crate::catalog::{ArtistRecommendations, CreditRun, Dismissal, DismissalKind, DismissalUndo};
use crate::library::{RadioShuffle, SharedTracks, shared_tracks};
use crate::playlist_choices::{ChoiceList, Destination};
use cover::Cover;
use share::Share;
use std::borrow::Borrow;

#[derive(Clone)]
pub(super) enum QueueMenuEntry {
    Queued {
        index: usize,
        arrangement: u64,
        /// Opened from the player bar or the player page, not from Up next.
        player: bool,
    },
    /// A song that Autoplay lists below the queue.
    Autoplay,
}

impl QueueMenuEntry {
    pub(super) fn is_current(&self, view: &Music, track: &Track) -> bool {
        match self {
            Self::Queued {
                index, arrangement, ..
            } => {
                let queue = &view.library.queue;
                *arrangement == queue.arrangement
                    && queue.track(*index).is_some_and(|item| item.id == track.id)
            }
            Self::Autoplay => view.autoplay_tracks.iter().any(|item| item.id == track.id),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum SignInPrompt {
    SaveToPlaylist,
    SaveToLibrary,
    Dislike,
    Subscribe,
    FavoriteArtists,
    Report,
}

impl SignInPrompt {
    fn message(self) -> &'static str {
        match self {
            Self::SaveToPlaylist => "Sign in to save to a playlist",
            Self::SaveToLibrary => "Sign in to save to your library",
            Self::Dislike => "Sign in to dislike this track",
            Self::Subscribe => "Sign in to subscribe",
            Self::FavoriteArtists => "Sign in to pick favorite artists",
            Self::Report => "Sign in to report this video",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum PageSort {
    Library,
    Playlist,
}

#[expect(
    clippy::large_enum_variant,
    reason = "only one overlay is open at a time, so its largest variant costs no memory worth boxing"
)]
#[derive(Clone)]
pub(in crate::app) enum Overlay {
    Help,
    Settings,
    /// The choices for a settings field, its focus handle and its bounds.
    SettingChoices(SettingMenu, Option<FocusHandle>, Rc<Cell<Bounds<Pixels>>>),
    /// The confirmation above Settings before a guest's History empties, and the row that
    /// opened it.
    ClearHistory(Option<FocusHandle>),
    SignIn {
        error: Option<String>,
    },
    /// music.youtube.com's anchored sign-in prompt popover for guest actions.
    SignInPrompt(SignInPrompt),
    Account,
    CountryPicker(Entity<CountryPicker>),
    Description {
        /// The web names only a podcast show above its description.
        title: Option<String>,
        text: String,
        /// Each link with its own Tab stop, as the web's links have.
        links: Vec<(std::ops::Range<usize>, reqwest::Url, FocusHandle)>,
    },
    Chapters(Box<Track>),
    CaptionTracks,
    Track {
        track: Track,
        index: Option<usize>,
        /// Set when opened from Up next, so the menu can remove that queue entry.
        queue_entry: Option<QueueMenuEntry>,
    },
    Collection(Collection),
    /// The selection toolbar's More actions menu.
    Selection,
    PlaylistPicker {
        /// One song from its menu, or the whole queue from Up next's Save.
        tracks: SharedTracks,
    },
    PlaylistForm {
        form: Entity<PlaylistForm>,
    },
    DeletePlaylist {
        id: String,
    },
    /// The confirmation an artist's Subscribed button opens.
    Unsubscribe(Collection),
    /// Sign-in worked, but no keyring can save it.
    NoKeyring(Arc<Session>),
    /// A song's credits, drawn by `credits_dialog`.
    SongText {
        id: u64,
        content: Option<Result<SongText, String>>,
    },
    /// A collection or library sort menu, drawn under its button.
    PageSort(PageSort),
    /// The Comments tab's sort menu, drawn in the panel under its button.
    CommentSort,
    Share(Share),
    /// The large copy of a header's cover.
    Cover(Cover),
}

impl Overlay {
    /// Popovers drawn in the page beside their button rather than above it. They leave the
    /// rest of the page clickable.
    pub(in crate::app) fn in_page(&self) -> bool {
        matches!(self, Self::PageSort(_) | Self::CommentSort)
    }

    /// The menus a More button opens.
    pub(in crate::app) fn is_more_menu(&self) -> bool {
        matches!(
            self,
            Self::Track { .. } | Self::Collection(_) | Self::Selection
        )
    }

    /// A More menu or sign-in prompt leaves the page under it live, as on the web: it keeps
    /// its hover, and a press outside closes the popover and still reaches what it landed on.
    pub(in crate::app) fn leaves_page_live(&self) -> bool {
        self.is_more_menu() || matches!(self, Self::SignInPrompt(_))
    }

    /// Arrow keys move between a menu's items, and choosing one closes the menu.
    pub(in crate::app) fn is_menu(&self) -> bool {
        matches!(
            self,
            Self::Track { .. }
                | Self::Collection(_)
                | Self::Selection
                | Self::SettingChoices(..)
                | Self::Account
                | Self::PageSort(_)
                | Self::CommentSort
        )
    }
}

#[derive(Clone)]
pub(in crate::app) enum OverlayPlacement {
    /// Where a right-click or anchored popover opened.
    Pointer(Point<Pixels>),
    /// Static bounds of the control that opened a menu or popover.
    Button(Bounds<Pixels>),
    /// Live bounds of the "More options" button whose menu is open, so the menu tracks it.
    MoreButton(ElementId, Rc<Cell<Bounds<Pixels>>>),
}

pub(in crate::app) struct OpenOverlay {
    pub(in crate::app) kind: Overlay,
    pub(in crate::app) submission_error: Option<String>,
    pub(in crate::app) placement: Option<OverlayPlacement>,
    /// The control focused when the overlay opened, which regains focus when it closes.
    pub(in crate::app) opener: Option<FocusHandle>,
    /// A click on a More button opened the overlay, rather than a key.
    pub(in crate::app) opened_by_click: bool,
    /// Where Tab goes from a More menu opened with a key: a song row's Like, as on the web.
    pub(in crate::app) menu_tab_target: Option<FocusHandle>,
    focused_scroll_item: Option<usize>,
    /// The field below an open menu has its own scroll position and focus.
    focused_setting: Option<(WeakFocusHandle, usize)>,
    /// Enter went to a page control while a sign-in prompt stayed open. Like a click
    /// outside, it closes the prompt once the control has acted, as on the web.
    pub(in crate::app) prompt_enter: bool,
    pub(in crate::app) _subscription: Option<Subscription>,
}

impl OpenOverlay {
    pub(in crate::app) fn new(kind: Overlay) -> Self {
        Self {
            kind,
            submission_error: None,
            placement: None,
            opener: None,
            opened_by_click: false,
            menu_tab_target: None,
            focused_scroll_item: None,
            focused_setting: None,
            prompt_enter: false,
            _subscription: None,
        }
    }

    pub(in crate::app) fn button_bounds(&self) -> Option<Bounds<Pixels>> {
        match &self.placement {
            Some(OverlayPlacement::MoreButton(_, bounds)) => Some(bounds.get()),
            Some(OverlayPlacement::Button(bounds)) => Some(*bounds),
            _ => None,
        }
    }

    pub(in crate::app) fn pointer(&self) -> Option<Point<Pixels>> {
        match self.placement {
            Some(OverlayPlacement::Pointer(point)) => Some(point),
            _ => None,
        }
    }
}

/// The fill of music.youtube.com's confirmation dialogs.
const CONFIRM_BACKGROUND: u32 = 0x282828;

fn overlay_surface() -> Div {
    div().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

fn toast_shadow() -> BoxShadow {
    BoxShadow::new(px(0.), px(2.), gpui::black().opacity(0.26)).blur_radius(px(2.5))
}

fn panel_shadow() -> Vec<BoxShadow> {
    vec![
        BoxShadow::new(px(0.), px(0.), gpui::black().opacity(0.15))
            .blur_radius(px(12.))
            .spread_radius(px(12.)),
    ]
}

/// The shadow of music.youtube.com's Settings and Keyboard shortcuts dialogs. GPUI blurs
/// with a sigma of `blur_radius`, CSS with half its blur, so each blur here is halved.
fn dialog_shadow() -> Vec<BoxShadow> {
    vec![
        BoxShadow::new(px(0.), px(16.), gpui::black().opacity(0.14))
            .blur_radius(px(12.))
            .spread_radius(px(2.)),
        BoxShadow::new(px(0.), px(6.), gpui::black().opacity(0.12))
            .blur_radius(px(15.))
            .spread_radius(px(5.)),
        BoxShadow::new(px(0.), px(8.), gpui::black().opacity(0.4))
            .blur_radius(px(5.))
            .spread_radius(px(-5.)),
    ]
}

impl Music {
    pub(in crate::app) fn overlay_kind(&self) -> Option<&Overlay> {
        self.overlay.as_ref().map(|overlay| &overlay.kind)
    }

    pub(in crate::app) fn overlay_kind_mut(&mut self) -> Option<&mut Overlay> {
        self.overlay.as_mut().map(|overlay| &mut overlay.kind)
    }

    pub(in crate::app) fn playlist_form(
        &mut self,
        edit: bool,
        initial_video_ids: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (id, title, description, privacy) = if edit {
            let Route::Browse(link) = &self.route else {
                return;
            };
            if !self.page.editable {
                return;
            }
            let privacy = match self.page.privacy.as_deref() {
                Some("PRIVATE") => Privacy::Private,
                Some("UNLISTED") => Privacy::Unlisted,
                Some("PUBLIC") => Privacy::Public,
                _ => {
                    self.error = Some(
                        "Refresh the playlist to load its current privacy before editing.".into(),
                    );
                    cx.notify();
                    return;
                }
            };
            let (title, description, privacy) =
                match self.sync.unconfirmed_details.get(playlist_id(&link.id)) {
                    Some(Mutation::EditPlaylist {
                        title,
                        description,
                        privacy,
                        ..
                    }) => (title, description, *privacy),
                    _ => (&self.page.title, &self.page.description, privacy),
                };
            (
                Some(link.id.clone()),
                title.clone(),
                description.clone(),
                privacy,
            )
        } else {
            (None, String::new(), String::new(), Privacy::Private)
        };
        let form = cx.new(|cx| PlaylistForm::new(title, description, privacy, cx));
        self.open_overlay(Overlay::PlaylistForm { form: form.clone() }, window, cx);
        if let Some(overlay) = &mut self.overlay {
            overlay._subscription = Some(cx.subscribe_in(
                &form,
                window,
                move |view, _, event, window, cx| match event {
                    PlaylistFormEvent::Save {
                        title,
                        description,
                        privacy,
                    } => {
                        let mutation = match &id {
                            Some(id) => Mutation::EditPlaylist {
                                id: id.clone(),
                                title: title.clone(),
                                description: description.clone(),
                                privacy: *privacy,
                            },
                            None => Mutation::CreatePlaylist {
                                title: title.clone(),
                                description: description.clone(),
                                privacy: *privacy,
                                initial_video_ids: initial_video_ids.clone(),
                            },
                        };
                        view.submit_edit(mutation, window, cx);
                    }
                    PlaylistFormEvent::Cancel => {
                        view.close_overlay(window, cx);
                    }
                },
            ));
        }
        window.focus(&form.focus_handle(cx), cx);
        self.error = None;
        cx.notify();
    }

    pub(in crate::app) fn delete_playlist_prompt(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Route::Browse(link) = &self.route else {
            return;
        };
        let delete = Overlay::DeletePlaylist {
            id: link.id.clone(),
        };
        self.open_overlay(delete, window, cx);
        self.error = None;
    }

    /// Show loaded destinations at once while YouTube Music returns this selection's choices.
    pub(in crate::app) fn playlist_picker(
        &mut self,
        tracks: Vec<Track>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.playlist_picker_for_snapshot(shared_tracks(tracks), window, cx);
    }

    pub(in crate::app) fn playlist_picker_for_snapshot(
        &mut self,
        tracks: SharedTracks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        self.picker_scroll = UniformListScrollHandle::new();
        self.picker_focus = VirtualListFocus::default();
        self.open_overlay(Overlay::PlaylistPicker { tracks }, window, cx);
        self.refresh_playlist_choices(cx);
    }

    pub(in crate::app) fn refresh_playlist_choices(&mut self, cx: &mut Context<Self>) {
        let Some(Overlay::PlaylistPicker { tracks }) = self.overlay_kind() else {
            return;
        };
        self.request(Query::PlaylistChoices(tracks.clone()), cx);
    }

    pub(in crate::app) fn record_recent_playlist(&mut self, id: &str) {
        let id = id.trim_start_matches("VL");
        if id.is_empty() || id == "LM" {
            return;
        }
        let promote = |list: &mut Vec<String>| {
            list.retain(|entry| entry != id);
            list.insert(0, id.to_owned());
            list.truncate(12);
        };
        promote(&mut self.recent_playlists);
        promote(&mut self.recent_save_ids);
        if let Some(index) = self
            .sidebar_playlists
            .iter()
            .position(|playlist| playlist.id.trim_start_matches("VL") == id)
            && index > 0
        {
            let playlist = self.sidebar_playlists.remove(index);
            self.sidebar_playlists.insert(0, playlist);
        }
        if let Some(choices) = &mut self.catalog_requests.playlist_choices {
            choices.merge_recent_saves(&self.recent_save_ids);
        }
    }

    pub(in crate::app) fn playlist_picker_choices(&self) -> ChoiceList<'_> {
        if let Some(choices) = &self.catalog_requests.playlist_choices {
            return ChoiceList::Server(choices);
        }
        let tracks = match self.overlay_kind() {
            Some(Overlay::PlaylistPicker { tracks }) => tracks.as_slice(),
            _ => &[],
        };
        ChoiceList::Library {
            playlists: &self.sidebar_playlists,
            tracks,
            recent_ids: &self.recent_playlists,
        }
    }

    /// The covers the Save to playlist dialog shows first, warmed while its menu is open.
    fn prefetch_playlist_covers(&mut self) {
        for url in self
            .recent_playlists
            .iter()
            .filter_map(|id| {
                self.sidebar_playlists
                    .iter()
                    .find(|playlist| {
                        playlist.details.editable && playlist.id.trim_start_matches("VL") == id
                    })
                    .and_then(|playlist| playlist.thumbnail.as_deref())
            })
            .take(4)
        {
            self.artwork
                .get(url, size(px(PICKER_RECENT_COVER), px(PICKER_RECENT_COVER)));
        }
        for url in self
            .sidebar_playlists
            .iter()
            .filter(|playlist| playlist.details.editable)
            .filter_map(|playlist| playlist.thumbnail.as_deref())
            .take(PICKER_PREFETCH)
        {
            self.artwork
                .get(url, size(px(PICKER_COVER), px(PICKER_COVER)));
        }
    }

    fn save_to_destination(
        &mut self,
        destination: &Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Overlay::PlaylistPicker { tracks }) = self.overlay_kind() else {
            return;
        };
        let mutation = match destination {
            Destination::Playlist(id) => Mutation::AddToPlaylist {
                id: id.clone(),
                tracks: tracks.clone(),
                duplicates: false,
            },
            Destination::LikedMusic => {
                let [track] = tracks.as_slice() else {
                    return;
                };
                Mutation::RateSong {
                    track: track.as_ref().clone(),
                    rating: Rating::Like,
                }
            }
        };
        self.submit_edit(mutation, window, cx);
    }

    fn submit_edit(&mut self, mutation: Mutation, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        let details = matches!(mutation, Mutation::EditPlaylist { .. }).then(|| mutation.clone());
        if self.mutate(mutation, cx) {
            if let Some(details) = details {
                self.sync.unconfirmed_details.insert(details.key(), details);
            }
            self.close_overlay(window, cx);
        } else if let Some(overlay) = &mut self.overlay {
            overlay.submission_error = self.error.take();
        }
    }

    pub(in crate::app) fn submission_error(&self) -> Option<&str> {
        self.overlay.as_ref()?.submission_error.as_deref()
    }

    /// The toast YouTube Music shows above the player bar, replacing any toast still showing.
    pub(in crate::app) fn show_toast(
        &mut self,
        text: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.show_toast_with_action(text.into(), toast_shadow(), None, TOAST_DURATION, cx);
    }

    pub(in crate::app) fn show_edit_error(
        &mut self,
        id: String,
        error: String,
        cx: &mut Context<Self>,
    ) {
        let toast =
            self.show_toast_with_action(error.into(), toast_shadow(), None, TOAST_DURATION, cx);
        toast.edit_error_for = Some(id);
    }

    pub(in crate::app) fn show_action_toast(
        &mut self,
        text: impl Into<SharedString>,
        action: ToastAction,
        cx: &mut Context<Self>,
    ) {
        self.show_toast_with_action(
            text.into(),
            toast_shadow(),
            Some(action),
            TOAST_ACTION_DURATION,
            cx,
        );
    }

    pub(in crate::app) fn dismiss_toast(&mut self, cx: &mut Context<Self>) {
        if self.toast.take().is_some() {
            self.toast_view.update(cx, |_, cx| cx.notify());
        }
    }

    pub(in crate::app) fn dismiss_order_toast(&mut self, cx: &mut Context<Self>) {
        if self.toast.as_ref().is_some_and(|toast| {
            matches!(
                toast.action,
                Some(ToastAction::RestoreOrder { .. } | ToastAction::RestoreQueue { .. })
            )
        }) {
            self.dismiss_toast(cx);
        }
    }

    pub(in crate::app) fn run_toast_action(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(action) = self
            .toast
            .as_ref()
            .filter(|toast| !toast.closing)
            .and_then(|toast| toast.action.clone())
        else {
            return false;
        };
        if !matches!(action, ToastAction::RetryCaptions { .. }) {
            self.error = None;
        }
        let accepted = match action {
            ToastAction::RetryCaptions { track_id } => {
                if self.wants_captions(track_id) {
                    self.player_command(|player| player.set_captions(true));
                }
                true
            }
            ToastAction::AddDuplicate { id, tracks } => self.mutate(
                Mutation::AddToPlaylist {
                    id,
                    tracks,
                    duplicates: true,
                },
                cx,
            ),
            ToastAction::RestoreCard { undo, card } => {
                self.mutate(Mutation::RestoreCard { undo, card }, cx)
            }
            ToastAction::UnhideArtist { artist, toggle } => {
                self.hide_artist(artist, toggle, false, cx);
                true
            }
            ToastAction::RestoreOrder {
                earlier,
                radio_shuffle,
            } => {
                self.cancel_queue_drag();
                if self.library.queue.restore_order(&earlier) {
                    self.library.queue.radio_shuffle = radio_shuffle;
                    self.save_shuffle_after(crate::library::INPUT_SAVE_DELAY, cx);
                    self.notify_playback(cx);
                }
                true
            }
            ToastAction::RestoreQueue {
                previous,
                position,
                measured_duration,
            } => {
                if self.library.queue.tracks.is_empty() {
                    self.library.queue = *previous;
                    self.measured_duration = measured_duration;
                    self.position = position;
                    if position > 0. {
                        self.keep_stopped_position();
                    }
                    self.save();
                    self.notify_playback(cx);
                }
                true
            }
        };
        if accepted {
            self.dismiss_toast(cx);
        }
        accepted
    }

    fn show_toast_with_action(
        &mut self,
        text: SharedString,
        shadow: BoxShadow,
        action: Option<ToastAction>,
        duration: Duration,
        cx: &mut Context<Self>,
    ) -> &mut Toast {
        let id = self
            .toast
            .as_ref()
            .map_or(0, |toast| toast.id.wrapping_add(1));
        let dismiss = cx.spawn(async move |view, cx| {
            cx.background_executor().timer(duration).await;
            let _ = view.update(cx, |view, cx| {
                if let Some(toast) = &mut view.toast
                    && toast.id == id
                {
                    toast.closing = true;
                    view.toast_view.update(cx, |_, cx| cx.notify());
                }
            });
            cx.background_executor().timer(TOAST_SLIDE).await;
            let _ = view.update(cx, |view, cx| {
                if view.toast.as_ref().is_some_and(|toast| toast.id == id) {
                    view.toast = None;
                    view.toast_view.update(cx, |_, cx| cx.notify());
                }
            });
        });
        let toast = self.toast.insert(Toast {
            id,
            text,
            action,
            edit_error_for: None,
            shadow,
            closing: false,
            _dismiss: dismiss,
        });
        self.toast_view.update(cx, |_, cx| cx.notify());
        toast
    }

    pub(in crate::app) fn country_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page.countries.is_empty() {
            return;
        }
        self.menu_scroll = ScrollHandle::new();
        let picker = cx.new(|cx| {
            CountryPicker::new(
                self.page.countries.clone(),
                self.page.country_divider,
                self.menu_scroll.clone(),
                cx,
            )
        });
        self.open_overlay(Overlay::CountryPicker(picker.clone()), window, cx);
        if let Some(overlay) = &mut self.overlay {
            overlay._subscription = Some(cx.subscribe_in(
                &picker,
                window,
                |view, picker, CountryPickerEvent::Choose(target), window, cx| {
                    if !matches!(view.overlay_kind(), Some(Overlay::CountryPicker(current)) if current == picker)
                    {
                        return;
                    }
                    view.close_overlay(window, cx);
                    view.navigate(Route::Browse(target.clone()), cx);
                },
            ));
        }
        window.focus(&picker.focus_handle(cx), cx);
    }

    pub(in crate::app) fn open_track_menu(
        &mut self,
        track: Track,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Only an editable playlist's own row offers anything for a greyed-out song.
        if track.details.unavailable
            && !(self.account.is_some() && self.page.editable && index.is_some())
        {
            return;
        }
        if self.account.is_some() {
            self.prefetch_playlist_covers();
        }
        self.open_overlay(
            Overlay::Track {
                track,
                index,
                queue_entry: None,
            },
            window,
            cx,
        );
        if let Some(overlay) = &mut self.overlay {
            overlay.placement = Some(OverlayPlacement::Pointer(window.mouse_position()));
        }
        self.menu_scroll = ScrollHandle::new();
    }

    pub(in crate::app) fn open_item_menu(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.row_item(index) {
            Some(Row::Track(track)) => {
                self.open_track_menu(track.as_ref().clone(), Some(index), window, cx)
            }
            Some(Row::Collection(collection)) => {
                self.open_collection_menu(collection.as_ref().clone(), window, cx)
            }
            _ => {}
        }
    }

    pub(in crate::app) fn open_collection_menu(
        &mut self,
        collection: Collection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_overlay(Overlay::Collection(collection), window, cx);
        if let Some(overlay) = &mut self.overlay {
            overlay.placement = Some(OverlayPlacement::Pointer(window.mouse_position()));
        }
        self.menu_scroll = ScrollHandle::new();
    }

    /// As on the web, Tab moves on from a sign-in prompt into the page and leaves the prompt
    /// open; the page then takes keys as usual until Escape or a click closes the prompt.
    pub(in crate::app) fn focus_left_prompt(&self, window: &Window, cx: &App) -> bool {
        matches!(self.overlay_kind(), Some(Overlay::SignInPrompt(_)))
            && !self.overlay_focus.contains_focused(window, cx)
    }

    pub(in crate::app) fn focus_scope(&self, window: &Window) -> &FocusHandle {
        match self.overlay_kind() {
            Some(Overlay::SettingChoices(..) | Overlay::ClearHistory(_)) => &self.settings_focus,
            Some(_) => &self.overlay_focus,
            None if self.guide_drawer
                && f32::from(window.viewport_size().width) < GUIDE_DRAWER_BELOW =>
            {
                &self.guide_focus
            }
            None => &self.focus,
        }
    }

    /// Scrollable menu and index of its first action. More menus start with a hidden title.
    pub(in crate::app) fn scrollable_menu(&self) -> Option<(&ScrollHandle, usize)> {
        let first = match self.overlay_kind()? {
            menu if menu.is_more_menu() => 1,
            Overlay::SettingChoices(..) | Overlay::CountryPicker(_) => 0,
            _ => return None,
        };
        Some((&self.menu_scroll, first))
    }

    pub(in crate::app) fn move_overlay_focus(
        &mut self,
        backward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picker = matches!(self.overlay_kind(), Some(Overlay::PlaylistPicker { .. }));
        if picker
            && let Some(current) = self.picker_focus.focused(window)
            && let Some(index) = self.playlist_picker_choices().index_of(&current)
            && let Some(next) = if backward {
                index.checked_sub(1)
            } else {
                index.checked_add(1)
            }
            && self.focus_picker_choice(next, window, cx)
        {
            return;
        }
        let from_category = self.focused_settings_category(window);
        let root = self.focus_scope(window);
        let current = window.focused(cx);
        // Only tab stops inside the dialog participate. Keep this derived from the
        // rendered controls so conditional menu actions cannot leave stale indices.
        window.focus(root, cx);
        window.focus_next(cx);
        let mut controls = Vec::new();
        while root.contains_focused(window, cx) {
            let Some(focus) = window.focused(cx) else {
                break;
            };
            if controls.first() == Some(&focus) {
                break;
            }
            controls.push(focus);
            window.focus_next(cx);
        }
        if matches!(self.overlay_kind(), Some(Overlay::Settings)) {
            let stop = from_category
                .or(self.settings_category_stop.filter(|_| backward))
                .unwrap_or(self.settings_section);
            let stop = &self.settings_categories[stop as usize];
            controls.retain(|focus| focus == stop || !self.settings_categories.contains(focus));
        }
        if controls.is_empty() {
            window.focus(root, cx);
            return;
        }
        let index = current.and_then(|focus| controls.iter().position(|item| *item == focus));
        let next = if backward {
            index.map_or(controls.len() - 1, |index| {
                (index + controls.len() - 1) % controls.len()
            })
        } else {
            index.map_or(0, |index| (index + 1) % controls.len())
        };
        window.focus(&controls[next], cx);
        if matches!(self.overlay_kind(), Some(Overlay::Settings)) {
            self.focus_setting(next, &controls[next]);
            cx.notify();
        }
        let to_category = self.focused_settings_category(window);
        if to_category.is_some() || (backward && from_category.is_some()) {
            self.settings_category_stop = to_category;
        }
        if let Some((scroll, first)) = self.scrollable_menu() {
            let row = next + first;
            scroll.scroll_to_item(row);
            if let Some(overlay) = &mut self.overlay {
                overlay.focused_scroll_item = Some(row);
            }
            cx.notify();
        }
        if matches!(
            self.overlay_kind(),
            Some(Overlay::Chapters(_) | Overlay::CaptionTracks)
        ) {
            let item = if next == 0 {
                0
            } else if matches!(self.overlay_kind(), Some(Overlay::Chapters(_))) {
                next + 1
            } else {
                next
            };
            self.overlay_scroll.scroll_to_item(item);
            cx.notify();
        }
        let share = matches!(self.overlay_kind(), Some(Overlay::Share(_)));
        if (picker || share)
            && let Some(overlay) = &mut self.overlay
        {
            if picker && self.picker_focus.focused(window).is_some() {
                overlay.focused_scroll_item = None;
                let index = if backward {
                    self.playlist_picker_choices().len().saturating_sub(1)
                } else {
                    0
                };
                self.focus_picker_choice(index, window, cx);
            } else {
                // Both strips start after Close. Each Share app includes its trailing gap.
                overlay.focused_scroll_item = next.checked_sub(1);
                if let Some(index) = overlay.focused_scroll_item {
                    let inset = if picker { FOCUS_RING } else { px(0.) };
                    reveal_in_strip(&self.overlay_scroll, index, inset);
                    cx.notify();
                }
            }
        }
    }

    fn focus_picker_choice(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(choice) = self.playlist_picker_choices().rows(index..index + 1).pop() else {
            return false;
        };
        self.picker_focus.focus(choice.target, window, cx);
        self.picker_scroll
            .scroll_to_item(index, ScrollStrategy::Nearest);
        cx.notify();
        true
    }

    /// Opens a dialog an account reply asks for. With the window closed it waits, unfocused,
    /// for the window to open again.
    pub(in crate::app) fn show_overlay(
        &mut self,
        overlay: Overlay,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        match window {
            Some(window) => self.open_overlay(overlay, window, cx),
            None => {
                self.overlay = Some(OpenOverlay::new(overlay));
                cx.notify();
            }
        }
    }

    /// Each top-level dialog, menu and popover opens here. It takes keyboard focus, Tab stays inside
    /// it (`move_overlay_focus`) except that Tab closes a More menu and moves on from a sign-in
    /// prompt, and `close_overlay` or `drop_overlay` returns focus to the
    /// control focused now, or to the page when that control has gone.
    pub(in crate::app) fn open_overlay(
        &mut self,
        overlay: Overlay,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_drag(window, cx);
        // Focus returns to the replaced overlay's opener, so it is this overlay's opener too.
        self.close_overlay(window, cx);
        if matches!(overlay, Overlay::Settings) {
            self.settings_section = SettingsSection::General;
            self.settings_listed = true;
            self.settings_category_stop = None;
        }
        let first_item = matches!(
            overlay,
            Overlay::Track { .. }
                | Overlay::Collection(_)
                | Overlay::Selection
                | Overlay::PageSort(_)
        );
        self.quiet_menu_button = false;
        self.overlay = Some(OpenOverlay {
            opener: window.focused(cx),
            ..OpenOverlay::new(overlay)
        });
        self.overlay_scroll = ScrollHandle::new();
        window.focus(&self.overlay_focus, cx);
        if first_item {
            // These menus start on their first item once it has rendered.
            let view = cx.weak_entity();
            window.on_next_frame(move |window, _| {
                window.on_next_frame(move |window, cx| {
                    let _ = view.update(cx, |view, cx| {
                        if view.overlay_focus.is_focused(window) {
                            view.move_overlay_focus(false, window, cx);
                        }
                    });
                });
            });
        }
        cx.notify();
    }

    pub(in crate::app) fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(overlay) = self.overlay.take() else {
            return;
        };
        // A stale sign-in dialog must not cancel a reconnect that started after it.
        if matches!(overlay.kind, Overlay::SignIn { .. })
            && matches!(
                self.account_operation,
                Some(AccountOperation::Connecting(..))
            )
        {
            self.cancel_connection(cx);
        }
        self.song_text.cancel();
        self.catalog_requests.cancel(CatalogTarget::PlaylistChoices);
        let opener = overlay.opener;
        return_focus(opener.clone(), &self.focus, window, cx);
        self.quiet_menu_button =
            overlay.opened_by_click && opener.is_some_and(|opener| opener.is_focused(window));
        cx.notify();
    }

    /// Close an overlay that a reply or page change made stale, where no window is at hand.
    /// Unlike `close_overlay` it cancels only song text (not sign-in or playlist-choice requests),
    /// and returns focus before the next frame.
    pub(in crate::app) fn drop_overlay(&mut self, cx: &mut Context<Self>) {
        let Some(overlay) = self.overlay.take() else {
            return;
        };
        self.song_text.cancel();
        let opener = overlay.opener;
        let view = cx.weak_entity();
        cx.defer(move |cx| {
            // An overlay opened meanwhile keeps the focus it took.
            let Ok(Some(page)) = view.read_with(cx, |view, _| {
                view.overlay.is_none().then(|| view.focus.clone())
            }) else {
                return;
            };
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, cx| {
                    return_focus(opener.clone(), &page, window, cx)
                });
            }
        });
        cx.notify();
    }

    /// Choosing a menu item closes the menu before its action runs. The action then starts
    /// from the opener's focus, and a dialog it opens returns there too.
    pub(in crate::app) fn choose_menu_item(
        &mut self,
        action: &dyn Fn(&mut Self, &mut Window, &mut Context<Self>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let button = self.overlay.as_ref().and_then(OpenOverlay::button_bounds);
        if self.overlay_kind().is_some_and(Overlay::is_menu) {
            self.close_overlay(window, cx);
        }
        action(self, window, cx);
        // A sign-in prompt from a menu hangs from the menu's button, as on the web.
        if let Some(overlay) = &mut self.overlay
            && matches!(overlay.kind, Overlay::SignInPrompt(_))
            && let Some(button) = button
        {
            overlay.placement = Some(OverlayPlacement::Button(button));
        }
        cx.notify();
    }

    pub(in crate::app) fn show_song_text(
        &mut self,
        query: TextQuery,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.account.as_ref().map(|account| account.session.clone());
        // Closing an overlay cancels song text, so close before this load starts.
        self.close_overlay(window, cx);
        match self.song_text.load(query, session) {
            Ok(id) => self.open_overlay(Overlay::SongText { id, content: None }, window, cx),
            Err(error) => self.error = Some(format!("{error:#}")),
        }
        cx.notify();
    }

    pub(in crate::app) fn menu_action(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        cx: &Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let id = id.into();
        let glyph = match &id {
            ElementId::Name(name) => match name.as_ref() {
                "menu-radio" => Some("mix"),
                "menu-shuffle" => Some("shuffle"),
                "menu-find" => Some("search"),
                "menu-next" => Some("menu-play-next"),
                "menu-enqueue" => Some("menu-add-queue"),
                "menu-library" => Some("bookmark"),
                "menu-like" => Some("thumb-up"),
                "menu-playlist" => Some("save-playlist"),
                "menu-remove-queue" => Some("menu-remove"),
                "menu-history" | "menu-remove-occurrence" => Some("menu-delete"),
                "menu-move-up" => Some("menu-up"),
                "menu-move-down" => Some("menu-down"),
                "menu-album" => Some("menu-album"),
                "menu-artist" => Some("menu-artist"),
                "menu-show" => Some("podcasts"),
                "menu-credits" => Some("menu-credits"),
                "menu-share" => Some("menu-share"),
                "menu-hide-artist" => Some("menu-eye-off"),
                "menu-not-interested" => Some("menu-not-interested"),
                "menu-dismiss" => Some("menu-remove"),
                "menu-unhide-artist" => Some("menu-eye"),
                "menu-sleep" => Some("menu-sleep"),
                "menu-stats" => Some("menu-stats"),
                "menu-report" => Some("menu-report"),
                "menu-episode" | "menu-chapters" => Some("description"),
                "menu-reset-progress" => Some("history"),
                "menu-captions" => Some("captions"),
                _ => None,
            },
            _ => None,
        };
        let label = label.into();
        div()
            .id(id)
            .role(Role::MenuItem)
            .aria_label(label.clone())
            .keyboard_control_on(self.theme, self.theme.panel)
            .w_full()
            .h(px(48.))
            .px(px(8.))
            .flex()
            .items_center()
            .cursor_pointer()
            .text_size(px(14.))
            .line_height(px(20.))
            // The web's menu items light up by a faint 5% white and draw their icons a shade off white.
            .hover(|d| d.bg(gpui::white().opacity(0.05)))
            .children(glyph.map(|glyph| {
                div()
                    .mx(px(8.))
                    .child(icon(glyph, 18., rgb(0xf1f1f1).into()))
            }))
            .child(div().mx(px(8.)).flex_1().min_w_0().pb(px(1.)).child(label))
            .on_click(
                cx.listener(move |view, _, window, cx| view.choose_menu_item(&action, window, cx)),
            )
            .into_any_element()
    }

    /// A menu item that starts `query`'s queue.
    fn menu_queue(
        &self,
        id: &'static str,
        label: &'static str,
        query: PlaybackQuery,
        cx: &Context<Self>,
    ) -> AnyElement {
        let pressed = query.clone();
        let item = self.menu_action(id, label, cx, move |view, _, cx| {
            view.start_queue(query.clone(), cx)
        });
        div()
            .queue_press(pressed, cx)
            .child(item)
            .into_any_element()
    }

    fn dismiss_layer(
        &self,
        dismiss: fn(&mut Self, &mut Window, &mut Context<Self>),
        cx: &Context<Self>,
    ) -> Div {
        let layer = div().absolute().inset_0().on_mouse_down(
            MouseButton::Left,
            cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                dismiss(view, window, cx);
            }),
        );
        // The header is the title bar on macOS, so a press on it still moves the window as
        // the system title bar does over a dialog. A click that doesn't move dismisses.
        #[cfg(target_os = "macos")]
        let layer = layer.when(self.window_buttons > 0., |layer| {
            layer.child(header::window_drag_area(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(HEADER_HEIGHT))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |view, _, window, cx| {
                            if std::mem::take(&mut view.window_drag) {
                                dismiss(view, window, cx);
                            }
                        }),
                    ),
                cx,
            ))
        });
        layer
    }

    fn anchored_menu(
        &self,
        position: Point<Pixels>,
        margin: Pixels,
        body: impl IntoElement,
        dismiss: fn(&mut Self, &mut Window, &mut Context<Self>),
        cx: &Context<Self>,
    ) -> Div {
        self.anchored_menu_from(position, Anchor::TopLeft, margin, body, dismiss, cx)
    }

    /// [`Self::anchored_menu`] with the body's `anchor` corner at `position`.
    fn anchored_menu_from(
        &self,
        position: Point<Pixels>,
        anchor: Anchor,
        margin: Pixels,
        body: impl IntoElement,
        dismiss: fn(&mut Self, &mut Window, &mut Context<Self>),
        cx: &Context<Self>,
    ) -> Div {
        self.dismiss_layer(dismiss, cx)
            .occlude()
            .child(self.anchored_body(position, anchor, margin, body))
    }

    fn anchored_body(
        &self,
        position: Point<Pixels>,
        anchor: Anchor,
        margin: Pixels,
        body: impl IntoElement,
    ) -> Anchored {
        anchored()
            .anchor(anchor)
            .position(position)
            .snap_to_window_with_margin(margin)
            .child(
                div()
                    .on_children_prepainted(self.covers_video())
                    .child(body),
            )
    }

    fn dismiss_action(
        &self,
        id: &'static str,
        label: &'static str,
        cx: &Context<Self>,
    ) -> AnyElement {
        self.menu_action(id, label, cx, Self::close_overlay)
    }

    fn overlay_close_button(&self, id: &'static str, cx: &Context<Self>) -> Stateful<Div> {
        button(id, "close", "Close or remove", self.theme)
            .on_click(cx.listener(|view, _, window, cx| view.close_overlay(window, cx)))
            .on_a11y_action(
                AccessibleAction::Click,
                assistive_press(cx, Self::close_overlay),
            )
    }

    fn dialog_dismiss(&self, id: &'static str, color: Hsla, cx: &Context<Self>) -> Stateful<Div> {
        icon_button(id, icon("close", 24., color), None, self.theme)
            .aria_label("Dismiss")
            .on_click(cx.listener(|view, _, window, cx| view.close_overlay(window, cx)))
    }

    /// How far a dialog `width` wide keeps from the top and bottom of the window: `margin`,
    /// or on macOS, if it would reach the window buttons in the header, enough to clear them.
    pub(in crate::app) fn dialog_margin(
        &self,
        viewport: Size<Pixels>,
        width: Pixels,
        margin: Pixels,
    ) -> Pixels {
        // AppKit draws the buttons from 20 to 74 pt across and 25 to 41 pt down.
        let beside_buttons = (viewport.width - width) / 2. >= px(self.window_buttons + 8.);
        if self.window_buttons == 0. || beside_buttons {
            return margin;
        }
        margin.max(px(48.))
    }

    /// Dims the page, and the video with it, with music.youtube.com's 30% black dialog
    /// backdrop.
    pub(in crate::app) fn backdrop(
        &self,
        name: impl Into<SharedString>,
        body: AnyElement,
        cx: &Context<Self>,
    ) -> AnyElement {
        self.dialog_layer(name, 0.3, cx)
            .child(body)
            .into_any_element()
    }

    /// The layer behind a dialog, dimming the window by `scrim` and closing it when clicked.
    fn dialog_layer(
        &self,
        name: impl Into<SharedString>,
        scrim: f32,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let covers = self.covers_video();
        let dimmed = self.player_page.video_dimmed.clone();
        self.dismiss_layer(Self::close_overlay, cx)
            .on_children_prepainted(move |bounds, window, cx| {
                #[cfg(all(test, unix))]
                crate::app::native_tests::layout::record_dialog(&bounds, cx);
                dimmed.set(true);
                covers(bounds, window, cx);
            })
            .id("dialog-focus")
            .track_focus(&self.overlay_focus)
            .tab_stop(false)
            .role(Role::Dialog)
            .aria_label(name)
            .bg(gpui::black().opacity(scrim))
            .flex()
            .items_center()
            .justify_center()
    }

    pub(in crate::app) fn render_overlay(
        &mut self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let overlay = self.overlay.as_ref()?;
        Some(match &overlay.kind {
            Overlay::Account => self.account_popup(window, cx),
            Overlay::SongText { content, .. } => {
                let content = content.clone();
                self.credits_dialog(content.as_ref(), window, cx)
            }
            Overlay::SignIn { error } => self.sign_in_dialog(error.as_deref(), cx),
            Overlay::SignInPrompt(prompt) => self.sign_in_prompt_popover(*prompt, window, cx),
            Overlay::Settings | Overlay::SettingChoices(..) | Overlay::ClearHistory(_) => {
                self.settings_dialog(window, cx)
            }
            Overlay::PlaylistPicker { .. } => self.playlist_picker_dialog(window, cx),
            Overlay::Share(share) => self.share_dialog(share, window, cx),
            Overlay::Cover(cover) => {
                let cover = cover.clone();
                self.cover_dialog(&cover, window, cx)
            }
            Overlay::Help => self.shortcuts_dialog(window, cx),
            Overlay::PageSort(_) | Overlay::CommentSort => return None,
            Overlay::CountryPicker(picker) => {
                // Like the web, the dropdown opens 8px below its button.
                let position = overlay.button_bounds().map_or_else(
                    || {
                        let viewport = window.viewport_size();
                        point(
                            (viewport.width - px(PICKER_WIDTH)) / 2.,
                            viewport.height / 6.,
                        )
                    },
                    |button| point(button.left(), button.bottom() + px(8.)),
                );
                self.anchored_menu(
                    position,
                    px(CountryPicker::MARGIN),
                    picker.clone(),
                    Self::close_overlay,
                    cx,
                )
                .id("menu-focus")
                .into_any_element()
            }
            Overlay::PlaylistForm { form, .. } => {
                let viewport = window.viewport_size();
                let width = px(480.).min(viewport.width * 0.9);
                let margin = self.dialog_margin(viewport, width, px(12.));
                let mut body = div()
                    .w(width)
                    .max_h(viewport.height - margin * 2.)
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(form.clone());
                if let Some(error) = self.submission_error() {
                    body = body.child(
                        div()
                            .flex_shrink_0()
                            .p(px(12.))
                            .bg(self.theme.panel)
                            .text_color(rgb(0xf1a6ae))
                            .child(error.to_owned()),
                    );
                }
                self.backdrop("Playlist details", body.into_any_element(), cx)
            }
            Overlay::Description { title, text, links } => {
                self.description_dialog(title.as_deref(), text, links, window, cx)
            }
            Overlay::Chapters(track) => self.chapters_dialog(track, window, cx),
            Overlay::CaptionTracks => self.caption_tracks_dialog(window, cx),
            Overlay::NoKeyring(session) => self.no_keyring_dialog(session, window, cx),
            Overlay::DeletePlaylist { id } => self.confirm_dialog(
                Some("Delete playlist"),
                "Are you sure you want to delete this playlist?".into(),
                "Delete",
                Mutation::DeletePlaylist { id: id.clone() },
                window,
                cx,
            ),
            Overlay::Unsubscribe(artist) => self.confirm_dialog(
                None,
                format!("Unsubscribe from {}?", artist.title).into(),
                "Unsubscribe",
                Mutation::CollectionLibrary {
                    collection: artist.clone(),
                    save: false,
                },
                window,
                cx,
            ),
            Overlay::Track {
                track,
                index,
                queue_entry,
            } => {
                let mut actions = self.song_menu_actions(track, *index, queue_entry.as_ref(), cx);
                if index.is_some() {
                    actions.extend(self.dismissal_actions(&track.details.dismissals, cx));
                }
                self.action_menu(&track.title, actions, window, cx)
            }
            Overlay::Collection(collection) => {
                let mut actions = self.collection_menu_actions(collection, cx);
                actions.extend(self.dismissal_actions(&collection.details.dismissals, cx));
                self.action_menu(&collection.title, actions, window, cx)
            }
            Overlay::Selection => self.action_menu("", self.selection_actions(cx), window, cx),
        })
    }

    fn overlay_frame(&self) -> Stateful<Div> {
        overlay_surface()
            .id("overlay-body")
            .overflow_y_scroll()
            .bg(self.theme.panel)
            .border_1()
            .border_color(self.theme.border)
    }

    fn overlay_header(&self, title: &str, cx: &Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .justify_between()
            .mb(px(24.))
            .gap(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .one_line()
                    .text_size(px(23.))
                    .font_weight(FontWeight::BOLD)
                    .child(title.to_owned()),
            )
            .child(self.overlay_close_button("close-overlay", cx))
    }

    fn dialog_body(&self, title: &str, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let viewport = window.viewport_size();
        let width = px(480.).min(viewport.width * 0.9);
        let margin = self.dialog_margin(viewport, width, viewport.height * 0.05);
        self.overlay_frame()
            .max_h(viewport.height - margin * 2.)
            .track_scroll(&self.overlay_scroll)
            .w(width)
            .p(px(28.))
            .rounded(px(12.))
            .child(self.overlay_header(title, cx))
    }

    fn menu_scroll_handle(&self, window: &Window, height: Pixels) -> &ScrollHandle {
        keep_menu_focus(window, &self.menu_scroll, height, || {
            self.overlay.as_ref()?.focused_scroll_item
        });
        &self.menu_scroll
    }

    fn action_menu(
        &self,
        title: &str,
        actions: impl IntoIterator<Item = AnyElement, IntoIter: ExactSizeIterator>,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let actions = actions.into_iter();
        let viewport = window.viewport_size();
        let [border, padding, row] = [1., 16., 48.].map(|length| window.pixel_snap(px(length)));
        let height = (border + padding) * 2. + row * actions.len() as f32;
        let menu = size(px(MENU_WIDTH), height);
        let place = match self
            .overlay
            .as_ref()
            .and_then(|overlay| overlay.placement.as_ref())
        {
            Some(OverlayPlacement::MoreButton(_, bounds)) => {
                menu_bounds(MenuTarget::Button(bounds.get()), menu, viewport)
            }
            Some(OverlayPlacement::Button(button)) => {
                menu_bounds(MenuTarget::Button(*button), menu, viewport)
            }
            Some(OverlayPlacement::Pointer(pointer)) => {
                menu_bounds(MenuTarget::Pointer(*pointer), menu, viewport)
            }
            None => Bounds::new(point(viewport.width / 2., viewport.height / 3.), menu),
        };
        let body = self
            .overlay_frame()
            .role(Role::Menu)
            .aria_label(title.to_owned())
            .w(px(MENU_WIDTH))
            .py(px(16.))
            .rounded(px(2.))
            .max_h(place.size.height)
            .track_scroll(self.menu_scroll_handle(window, place.size.height))
            // Stands in for a dialog's header, which counts toward the scroll index.
            .child(div())
            .children(actions)
            .map(|body| Self::over_live_page(body, cx));
        div()
            .id("menu-focus")
            .child(self.anchored_body(place.origin, Anchor::TopLeft, px(0.), body))
            .into_any_element()
    }

    /// The body of an overlay that [leaves the page live](Overlay::leaves_page_live).
    fn over_live_page<E: InteractiveElement>(body: E, cx: &Context<Self>) -> E {
        body.occlude()
            .on_mouse_down_out(cx.listener(|view, _, window, cx| view.close_overlay(window, cx)))
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(Self::mouse_history),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(Self::mouse_history),
            )
    }

    /// The whole page description, laid out like music.youtube.com's dialog: a close
    /// button over a divider, then the text with its links in white.
    fn description_dialog(
        &self,
        title: Option<&str>,
        text: &str,
        links: &[(std::ops::Range<usize>, reqwest::Url, FocusHandle)],
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let longest = text
            .lines()
            .map(|line| text_width(line, roboto(), px(14.), window))
            .fold(px(0.), Pixels::max);
        let white = gpui::white();
        let highlight = HighlightStyle {
            color: Some(white),
            ..Default::default()
        };
        // The web keeps 40 px beside the dialog and 24 px above and below it.
        let viewport = window.viewport_size();
        let width = (viewport.width - px(80.)).min(px(648.));
        let width = match title {
            Some(_) => width,
            None => width.min(longest.ceil() + px(48.)),
        };
        let style = sized_style(14., window);
        let broken = BrokenText::new(text.to_owned().into(), &style, width - px(47.), window);
        let text = broken.text.clone();
        let links: Vec<_> = links
            .iter()
            .map(|(range, url, focus)| (broken.range(range.clone()), url, focus))
            .collect();
        let styled = StyledText::new(text.clone())
            .with_highlights(links.iter().map(|(range, ..)| (range.clone(), highlight)));
        let layout = styled.layout().clone();
        let ranges = links.iter().map(|(range, ..)| range.clone()).collect();
        let urls: Vec<_> = links.iter().map(|(_, url, _)| (*url).clone()).collect();
        // Like the web's links, each is a Tab stop after the close button that Enter opens.
        let stops = links
            .iter()
            .enumerate()
            .map(|(index, (range, url, focus))| {
                let url = (*url).clone();
                div()
                    .id(("description-link", index))
                    .track_focus(focus)
                    .role(Role::Link)
                    .aria_label(text.get(range.clone()).unwrap_or_default().to_owned())
                    .absolute()
                    .size(px(0.))
                    .on_click(move |_, _, cx| cx.open_url(url.as_str()))
            });
        let rings: Vec<_> = links
            .iter()
            .map(|(range, _, focus)| (range.clone(), (*focus).clone()))
            .collect();
        let scroll = self.overlay_scroll.clone();
        let shown = text.clone();
        let ring = canvas(
            |_, _, _| {},
            move |_, _, window, cx| {
                let focused = rings.iter().position(|(_, focus)| focus.is_focused(window));
                let revealed = window.use_keyed_state("description-link-focus", cx, |_, _| None);
                let moved = revealed.update(cx, |revealed, _| {
                    std::mem::replace(revealed, focused) != focused
                });
                let Some((range, _)) = focused.map(|index| &rings[index]) else {
                    return;
                };
                let fragments = link_fragments(&layout, &shown, range.clone());
                // Bring a link into view when it takes focus, then let the text scroll freely.
                let view = scroll.bounds();
                if moved && let (Some(first), Some(last)) = (fragments.first(), fragments.last()) {
                    let offset = scroll.offset();
                    let shift = if first.top() < view.top() {
                        view.top() - first.top()
                    } else if last.bottom() > view.bottom() {
                        (view.bottom() - last.bottom()).max(view.top() - first.top())
                    } else {
                        px(0.)
                    };
                    if shift != px(0.) {
                        scroll.set_offset(point(offset.x, offset.y + shift));
                        window.refresh();
                    }
                }
                // The ring the app draws around other focused links (see
                // `keyboard_focus_style`): 2px #3ea6ff on the edge, 1px white outside it.
                for fragment in fragments {
                    window.paint_quad(quad(
                        fragment.dilate(px(2.)),
                        px(4.),
                        gpui::transparent_black(),
                        px(1.),
                        white,
                        BorderStyle::Solid,
                    ));
                    window.paint_quad(quad(
                        fragment.dilate(px(1.)),
                        px(3.),
                        gpui::transparent_black(),
                        px(2.),
                        rgb(0x3ea6ff),
                        BorderStyle::Solid,
                    ));
                }
            },
        )
        .absolute()
        .inset_0();
        let close = self.overlay_close_button("close-overlay", cx);
        let body = overlay_surface()
            .id("overlay-body")
            .w(width)
            .max_h(viewport.height - self.dialog_margin(viewport, width, px(24.)) * 2.)
            .flex()
            .flex_col()
            .rounded(px(12.))
            .bg(rgb(0x212121))
            .shadow(panel_shadow())
            .child(
                div()
                    .h(px(63.))
                    .flex_shrink_0()
                    .pl(px(8.))
                    .pr(px(12.))
                    .border_b_1()
                    .border_color(white.opacity(0.1))
                    .flex()
                    .items_start()
                    .children(title.map(|title| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .one_line()
                            .pt(px(18.))
                            .pl(px(16.))
                            .text_size(px(20.))
                            .line_height(px(24.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(title.to_owned())
                    }))
                    .child(close.mt(px(10.))),
            )
            .child(
                div()
                    .id("description-text")
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.overlay_scroll)
                    .p(px(24.))
                    .text_size(px(14.))
                    .line_height(px(19.6))
                    .text_color(white.opacity(0.7))
                    .child(
                        div()
                            .relative()
                            .hanging_space(14.)
                            .child(
                                InteractiveText::new("description-links", styled)
                                    .on_click(ranges, move |index, _, cx| {
                                        cx.open_url(urls[index].as_str())
                                    }),
                            )
                            .children(stops)
                            .child(ring),
                    ),
            );
        self.backdrop("Description", body.into_any_element(), cx)
    }

    fn chapters_dialog(&self, track: &Track, window: &Window, cx: &Context<Self>) -> AnyElement {
        let body = self.dialog_body("Chapters", window, cx).child(
            div()
                .mb(px(18.))
                .text_size(px(18.))
                .font_weight(FontWeight::BOLD)
                .child(wrapping_text(left_to_right(track.title.clone()))),
        );
        let Some(episode) = &track.details.episode else {
            return self.backdrop("Chapters", body.into_any_element(), cx);
        };
        let selected = Rc::new(track.clone());
        let chapters = episode.chapters.iter().enumerate().map(|(index, chapter)| {
            let selected = selected.clone();
            let seconds = chapter.start_seconds;
            div()
                .id(("chapter", index))
                .role(Role::Button)
                .aria_label(format!("{} {}", clock(seconds as f64), chapter.title))
                .keyboard_control_on(self.theme, self.theme.panel)
                .py(px(12.))
                .px(px(8.))
                .flex()
                .items_start()
                .gap(px(14.))
                .text_size(px(14.))
                .cursor_pointer()
                .hover(|style| style.bg(self.theme.raised))
                .child(
                    div()
                        .w(px(64.))
                        .flex_shrink_0()
                        .text_color(self.theme.muted)
                        .child(clock(seconds as f64)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(wrapping_text(chapter.title.clone())),
                )
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.close_overlay(window, cx);
                    view.play_from_timestamp(Some((*selected).clone()), seconds as f64, cx);
                }))
        });
        self.backdrop("Chapters", body.children(chapters).into_any_element(), cx)
    }

    fn caption_tracks_dialog(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let body = self.dialog_body("Caption track", window, cx);
        let auto_selected = self.library.caption_language.is_none();
        let automatic = div()
            .id("caption-track-auto")
            .role(Role::Button)
            .aria_label("Automatic")
            .keyboard_control_on(self.theme, self.theme.panel)
            .py(px(12.))
            .px(px(8.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .text_size(px(14.))
            .cursor_pointer()
            .hover(|style| style.bg(self.theme.raised))
            .child(div().flex_1().min_w_0().child("Automatic"))
            .when(auto_selected, |row| {
                row.child(icon("check", 18., self.theme.text))
            })
            .on_click(cx.listener(|view, _, window, cx| {
                view.close_overlay(window, cx);
                view.set_caption_language(None, None, cx);
            }));
        let tracks = self
            .caption_tracks
            .iter()
            .enumerate()
            .map(|(index, track)| {
                let selected = !auto_selected && self.active_caption == Some(index);
                let preference = crate::player::CaptionPreference {
                    language: track.language.clone(),
                    auto: track.auto,
                };
                let label = track.label.clone();
                div()
                    .id(("caption-track", index))
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .keyboard_control_on(self.theme, self.theme.panel)
                    .py(px(12.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .text_size(px(14.))
                    .cursor_pointer()
                    .hover(|style| style.bg(self.theme.raised))
                    .child(div().flex_1().min_w_0().child(label.clone()))
                    .when(selected, |row| {
                        row.child(icon("check", 18., self.theme.text))
                    })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.close_overlay(window, cx);
                        view.set_caption_language(Some(preference.clone()), Some(&label), cx);
                    }))
            });
        self.backdrop(
            "Caption track",
            body.child(automatic).children(tracks).into_any_element(),
            cx,
        )
    }

    fn no_keyring_dialog(
        &self,
        session: &Arc<Session>,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let body = self.dialog_body("No keyring found", window, cx)
            .child(div().mb(px(12.)).child(text!(
                "You're signed in until you quit. To stay signed in, install and start a keyring such as GNOME Keyring, then sign in again."
            )))
            .child(div().mb(px(18.)).text_color(self.theme.muted).child(text!(
                "Or save your session unencrypted in a file only your user can read."
            )));
        let session = session.clone();
        let body = body.child(self.menu_action(
            "save-without-keyring",
            "Save without a keyring",
            cx,
            move |view, window, cx| {
                if view
                    .account_commands
                    .try_send(crate::account::Command::SaveWithoutKeyring(session.clone()))
                    .is_err()
                {
                    view.error = Some("Could not save the account. Try again.".into());
                }
                view.close_overlay(window, cx);
            },
        ));
        let body = body.child(self.dismiss_action("not-now-keyring", "Not now", cx));
        self.backdrop("No keyring found", body.into_any_element(), cx)
    }

    /// music.youtube.com's confirmation before a change it cannot undo: as wide as its text
    /// up to 688 px, with Cancel and `label` at the bottom right.
    fn confirm_dialog(
        &self,
        title: Option<&'static str>,
        message: SharedString,
        label: &'static str,
        mutation: Mutation,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let name = title.map_or_else(|| message.clone(), SharedString::from);
        let body = overlay_surface()
            .id("confirm-dialog")
            .max_w(px(688.).min(window.viewport_size().width - px(80.)))
            .flex()
            .flex_col()
            .rounded(px(12.))
            .bg(rgb(CONFIRM_BACKGROUND))
            .shadow(panel_shadow())
            .child(
                div()
                    .px(px(24.))
                    .pt(px(28.))
                    .pb(px(24.))
                    .text_size(px(14.))
                    .line_height(px(20.))
                    .text_color(rgb(0xaaaaaa))
                    .children(title.map(|title| {
                        div()
                            .mt(px(-4.))
                            .mb(px(20.))
                            .text_size(px(20.))
                            .line_height(px(28.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xf1f1f1))
                            .child(title)
                    }))
                    .child(text!(message))
                    .children(self.submission_error().map(dialog_error)),
            )
            .child(
                div()
                    .p(px(8.))
                    .pl(px(32.))
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(self.confirm_button("cancel", "Cancel", 0xf1f1f1).on_click(
                        cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                    ))
                    .child(
                        self.confirm_button("confirm", label, 0xf1f1f1)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.submit_edit(mutation.clone(), window, cx);
                            })),
                    ),
            );
        self.backdrop(name, body.into_any_element(), cx)
    }

    fn confirm_button(&self, id: &'static str, label: &'static str, color: u32) -> Stateful<Div> {
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .keyboard_control_on(self.theme, rgb(CONFIRM_BACKGROUND))
            .h(px(36.))
            .px(px(16.))
            .flex()
            .items_center()
            .rounded(px(18.))
            .text_size(px(14.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(color))
            .cursor_pointer()
            .hover(|style| style.bg(gpui::white().opacity(0.1)))
            .child(label)
    }

    fn collection_menu_actions(
        &self,
        collection: &Collection,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let on_page =
            self.route.collection_browse_id(self.account.is_some()) == Some(collection.id.as_str());
        let artist_header = on_page && collection.id.starts_with("UC");
        let album = collection.id.starts_with("MPRE");
        let playlist = collection.id.starts_with("VL");
        let podcast = collection.id.starts_with("MPSP");
        // An album or playlist's own header menu omits Save to library because public
        // ones show the Save button beside it and owned ones cannot be saved.
        let header = on_page && (album || playlist);
        let owned = self.is_owned_playlist(collection);
        let podcast_header = on_page && podcast;
        let artist = if header {
            self.page
                .header
                .as_ref()
                .and_then(|header| header.artist.iter().find_map(CreditRun::link))
                .cloned()
        } else {
            collection
                .details
                .subtitle_runs
                .iter()
                .filter_map(CreditRun::link)
                .find(|link| link.id.starts_with("UC"))
                .cloned()
        };
        let saved = self.is_saved(collection);
        let recommendations = artist_header
            .then(|| self.page.header.as_ref()?.recommendations.clone())
            .flatten();
        let kind = if album { "Album" } else { "Playlist" };
        let local_likes = self.account.is_none() && collection.id == LIKED_MUSIC_ID;
        let items = collection_actions(
            collection,
            CollectionMenuPlace {
                local_likes,
                artist_header,
                header,
                owned,
                podcast_header,
                search_row: matches!(self.route, Route::Search(_)),
                has_artist: artist.is_some(),
                saved,
                recommendations_hidden: recommendations.as_ref().map(|toggle| toggle.hidden),
            },
        );
        items
            .into_iter()
            .filter_map(|action| match action {
                CollectionAction::ShufflePlay => {
                    let query = PlaybackQuery::collection(collection, PlaybackOrder::Shuffled)?;
                    Some(self.menu_queue("menu-shuffle", "Shuffle play", query, cx))
                }
                CollectionAction::Find(label) => Some(self.menu_action(
                    "menu-find",
                    label,
                    cx,
                    |view, window, cx| view.open_playlist_find(window, cx),
                )),
                CollectionAction::StartMix => {
                    let query = PlaybackQuery::mix(collection)?;
                    Some(self.menu_queue("menu-radio", "Start mix", query, cx))
                }
                CollectionAction::PlayNext | CollectionAction::AddToQueue => {
                    let (id, label, place, message) = if action == CollectionAction::PlayNext {
                        ("menu-next", "Play next", QueuePlace::Next, "will play next")
                    } else {
                        (
                            "menu-enqueue",
                            "Add to queue",
                            QueuePlace::End,
                            "added to queue",
                        )
                    };
                    let collection = collection.clone();
                    Some(self.menu_action(id, label, cx, move |view, _, cx| {
                        if local_likes {
                            let tracks = view.library.liked.playable();
                            if tracks.is_empty() {
                                view.show_toast("No songs here yet.", cx);
                                return;
                            }
                            view.add_to_queue(place, tracks.iter().cloned(), cx);
                            view.show_toast(format!("{kind} {message}"), cx);
                            return;
                        }
                        view.with_collection_tracks(
                            &collection,
                            CollectionTrackSource::ReusePage,
                            cx,
                            move |view, tracks, _, cx| {
                                view.add_to_queue(place, tracks, cx);
                                view.show_toast(format!("{kind} {message}"), cx);
                            },
                        )
                    }))
                }
                CollectionAction::SaveLibrary(label) => {
                    let selected = collection.clone();
                    Some(
                        self.menu_action("menu-library", label, cx, move |view, window, cx| {
                            if selected.id.starts_with("UC") && view.account.is_none() {
                                view.open_sign_in_prompt(SignInPrompt::Subscribe, window, cx);
                                return;
                            }
                            view.save_collection(selected.clone(), cx);
                        }),
                    )
                }
                CollectionAction::SaveToPlaylist => {
                    let saved = collection.clone();
                    Some(self.menu_action(
                        "menu-playlist",
                        "Save to playlist",
                        cx,
                        move |view, window, cx| {
                            if view.account.is_none() {
                                view.open_sign_in_prompt(SignInPrompt::SaveToPlaylist, window, cx);
                                return;
                            }
                            view.with_collection_tracks(
                                &saved,
                                CollectionTrackSource::Browse,
                                cx,
                                |view, tracks, window, cx| {
                                    if let Some(window) = window {
                                        view.playlist_picker_for_snapshot(
                                            Arc::new(tracks),
                                            window,
                                            cx,
                                        );
                                    }
                                },
                            )
                        },
                    ))
                }
                CollectionAction::GoToArtist => {
                    let artist = Route::Browse(artist.clone()?);
                    let opened = artist.clone();
                    let item =
                        self.menu_action("menu-artist", "Go to artist", cx, move |view, _, cx| {
                            view.navigate(opened.clone(), cx)
                        });
                    Some(div().page_link(artist, cx).child(item).into_any_element())
                }
                CollectionAction::Share => {
                    let shared = collection.clone();
                    Some(
                        self.menu_action("menu-share", "Share", cx, move |view, window, cx| {
                            view.share_collection(&shared, window, cx)
                        }),
                    )
                }
                CollectionAction::Recommendations { hidden } => {
                    let toggle = recommendations.clone()?;
                    let artist = collection.id.clone();
                    let (id, label) = if hidden {
                        ("menu-unhide-artist", "Unhide artist recommendations")
                    } else {
                        ("menu-hide-artist", "Hide artist recommendations")
                    };
                    Some(self.menu_action(id, label, cx, move |view, window, cx| {
                        // YouTube refuses this for guests, though its website shows them the toast.
                        if view.account.is_none() {
                            view.open_sign_in_prompt(SignInPrompt::Dislike, window, cx);
                            return;
                        }
                        view.hide_artist(artist.clone(), toggle.clone(), !hidden, cx)
                    }))
                }
            })
            .collect()
    }
}

impl Music {
    /// The ways YouTube Music offers to take this card off Home.
    fn dismissal_actions(
        &self,
        dismissals: &Arc<[Dismissal]>,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        if !self.route.is_home() {
            return Vec::new();
        }
        dismissals
            .iter()
            .map(|dismissal| {
                let id = match dismissal.kind {
                    DismissalKind::NotInterested => "menu-not-interested",
                    DismissalKind::HideCreator => "menu-hide-artist",
                    DismissalKind::Other => "menu-dismiss",
                };
                let dismissal = dismissal.clone();
                self.menu_action(id, dismissal.label.clone(), cx, move |view, window, cx| {
                    // YouTube refuses these for guests, though its website shows them the toast.
                    if view.account.is_none() {
                        view.open_sign_in_prompt(SignInPrompt::Dislike, window, cx);
                        return;
                    }
                    let dismissal = dismissal.clone();
                    view.mutate(Mutation::DismissCard { dismissal }, cx);
                })
            })
            .collect()
    }

    /// The card on screen that `dismissal` takes off Home.
    pub(in crate::app) fn home_card(&self, dismissal: &Dismissal) -> Option<Box<HomeCard>> {
        self.page.shelves.iter().find_map(|shelf| {
            let index = shelf.items.iter().position(|item| {
                item.dismissals()
                    .iter()
                    .any(|offered| offered.token == dismissal.token)
            })?;
            Some(Box::new(HomeCard {
                item: shelf.items[index].clone(),
                shelf: shelf.title.clone(),
                index,
            }))
        })
    }

    pub(in crate::app) fn show_dismissal_toast(
        &mut self,
        dismissal: Dismissal,
        card: Option<Box<HomeCard>>,
        cx: &mut Context<Self>,
    ) {
        match (dismissal.undo, card) {
            (Some(undo), Some(card)) => self.show_action_toast(
                dismissal.confirmation,
                ToastAction::RestoreCard { undo, card },
                cx,
            ),
            _ => self.show_toast(dismissal.confirmation, cx),
        }
    }

    /// Covers, titles and bylines under "All playlists", with a fixed New playlist footer.
    fn playlist_picker_dialog(&mut self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let theme = self.theme;
        let divider = gpui::white().opacity(0.1);
        let choices = self.playlist_picker_choices();
        let recent = choices.recent();
        let recent_title: SharedString = choices.recent_title().to_owned().into();
        let playlists_title: SharedString = choices.playlists_title().to_owned().into();
        let count = choices.len();
        let empty = choices.empty_message().cloned();
        let viewport = window.viewport_size();
        let width = px(386.).min(viewport.width - px(32.));
        let margin = self.dialog_margin(viewport, width, px(16.));
        let available = viewport.height - margin * 2.;
        // Leave three quarters of the window below the title, using the full
        // available height in short windows so a retry still leaves room to scroll.
        let height = (viewport.height * 0.75 + px(66.))
            .max(px(480.))
            .min(available);
        let compact = height < px(480.);
        let spacing = if compact { 8. } else { 20. };
        let cover_size = if compact {
            PICKER_COVER
        } else {
            PICKER_RECENT_COVER
        };
        let list_height = px(count as f32 * PICKER_ROW + PICKER_LIST_TOP);
        let mut body = overlay_surface()
            .id("overlay-body")
            .relative()
            .w(width)
            .min_w_0()
            .max_h(height)
            .pb(px(PICKER_FOOTER))
            .flex()
            .flex_col()
            .bg(theme.panel)
            .border_1()
            .border_color(divider)
            .rounded(px(2.))
            .child(
                div()
                    .min_h(px(if compact { 56. } else { 64. }))
                    .flex_shrink_0()
                    .pl(px(24.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(divider)
                    .child(
                        div()
                            .text_size(px(24.))
                            .line_height(px(29.))
                            .font_weight(FontWeight::BOLD)
                            .child("Save to playlist"),
                    )
                    .child(
                        tinted_button(
                            "close-overlay",
                            "close",
                            "Close or remove",
                            rgb(0xaaaaaa),
                            theme,
                        )
                        .mr(px(17.))
                        .on_click(
                            cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                        ),
                    ),
            );
        if !recent.is_empty() {
            scrolling::keep_scroll_focus(
                window,
                &self.overlay_scroll,
                Axis::Horizontal,
                width - px(2.),
                FOCUS_RING,
                || self.overlay.as_ref()?.focused_scroll_item,
            );
            let cards: Vec<_> = recent
                .into_iter()
                .map(|choice| {
                    let cover = self.art(
                        choice.thumbnail.as_deref(),
                        cover_size,
                        ArtworkShape::Square,
                    );
                    let destination = choice.target;
                    let id = match &destination {
                        Destination::Playlist(id) => ElementId::from(format!("save-recent-{id}")),
                        Destination::LikedMusic => ElementId::from("save-recent-liked-music"),
                    };
                    div()
                        .id(id)
                        .role(Role::Button)
                        .aria_label(choice.title.clone())
                        .keyboard_control_on(theme, theme.panel)
                        .w(px(PICKER_RECENT_COVER))
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|card| card.bg(gpui::white().opacity(0.05)))
                        .child(cover)
                        .child(
                            full_text(div().id("title"), choice.title.clone(), theme)
                                .mt(px(if compact { 4. } else { 8. }))
                                .w_full()
                                .one_line()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .font_weight(FontWeight::NORMAL)
                                .child(ClampedText::single_line(choice.title)),
                        )
                        .when(!choice.byline.is_empty(), |card| {
                            card.child(
                                full_text(div().id("byline"), choice.byline.clone(), theme)
                                    .mt(px(2.))
                                    .w_full()
                                    .one_line()
                                    .text_size(px(12.))
                                    .line_height(px(16.))
                                    .text_color(gpui::white().opacity(0.7))
                                    .child(ClampedText::single_line(choice.byline)),
                            )
                        })
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.save_to_destination(&destination, window, cx);
                        }))
                })
                .collect();
            body = body
                .child(
                    div()
                        .mt(px(spacing))
                        .flex_shrink_0()
                        .ml(px(24.))
                        .text_size(px(14.))
                        .line_height(px(17.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(recent_title),
                )
                .child(
                    div()
                        .id("playlist-recent")
                        .flex_shrink_0()
                        .w_full()
                        .overflow_x_scroll()
                        .restrict_scroll_to_axis()
                        .track_scroll(&self.overlay_scroll)
                        .border_b_1()
                        .border_color(divider)
                        .px(px(24.))
                        .pt(px(if compact { 4. } else { 12. }))
                        .pb(px(spacing))
                        .flex()
                        .gap(px(16.))
                        .children(cards),
                );
        }
        if count > 0 {
            body = body
                .child(
                    div()
                        .mt(px(spacing))
                        .flex_shrink_0()
                        .ml(px(24.))
                        .text_size(px(14.))
                        .line_height(px(17.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(playlists_title),
                )
                .child(
                    uniform_list(
                        "playlist-choices",
                        count,
                        cx.processor(move |view, range: std::ops::Range<usize>, window, cx| {
                            let measuring = range == (0..1);
                            let choices = view.playlist_picker_choices().rows(range);
                            // Row zero also serves the uniform list's sizing pass.
                            if !measuring {
                                view.picker_focus.retain_visible(window, |target| {
                                    choices.iter().any(|choice| &choice.target == target)
                                });
                            }
                            choices
                                .into_iter()
                                .map(|choice| {
                                    let cover = view.art(
                                        choice.thumbnail.as_deref(),
                                        PICKER_COVER,
                                        ArtworkShape::Rounded(2.),
                                    );
                                    let destination = choice.target;
                                    let privacy = choice.privacy.map(|privacy| match privacy {
                                        Privacy::Private => "Private",
                                        Privacy::Unlisted => "Unlisted",
                                        Privacy::Public => "Public",
                                    });
                                    let byline = match (privacy, choice.byline.is_empty()) {
                                        (Some(privacy), false) => {
                                            format!("{} • {privacy}", choice.byline)
                                        }
                                        (Some(privacy), true) => privacy.into(),
                                        (None, _) => choice.byline.clone(),
                                    };
                                    div()
                                        // A service reply can reorder rows between mouse-down and mouse-up.
                                        .id(match &destination {
                                            Destination::Playlist(id) => {
                                                ElementId::from(format!("save-destination-{id}"))
                                            }
                                            Destination::LikedMusic => {
                                                ElementId::from("save-liked-music")
                                            }
                                        })
                                        .role(Role::Button)
                                        .aria_label(choice.title.clone())
                                        .keyboard_control_on(view.theme, view.theme.panel)
                                        .track_focus(
                                            &view.picker_focus.handle(destination.clone(), cx),
                                        )
                                        .w_full()
                                        .h(px(PICKER_ROW))
                                        .px(px(24.))
                                        .flex()
                                        .items_center()
                                        .cursor_pointer()
                                        .hover(|row| row.bg(gpui::white().opacity(0.05)))
                                        .child(cover)
                                        .child(
                                            div()
                                                .ml(px(16.))
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .flex_col()
                                                .gap(px(4.))
                                                .text_size(px(14.))
                                                .line_height(px(20.))
                                                .child(
                                                    full_text(
                                                        div().id("title"),
                                                        choice.title.clone(),
                                                        theme,
                                                    )
                                                    .one_line()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(ClampedText::single_line(
                                                        choice.title.clone(),
                                                    )),
                                                )
                                                .when(!byline.is_empty(), |text| {
                                                    text.child(
                                                        full_text(
                                                            div().id("byline"),
                                                            byline.clone(),
                                                            theme,
                                                        )
                                                        .one_line()
                                                        .text_color(gpui::white().opacity(0.7))
                                                        .child(ClampedText::single_line(byline)),
                                                    )
                                                }),
                                        )
                                        .when(choice.pinned, |row| {
                                            row.child(icon(
                                                "playlist-pin",
                                                20.,
                                                gpui::white().opacity(0.7),
                                            ))
                                        })
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            view.save_to_destination(&destination, window, cx);
                                        }))
                                        .into_any_element()
                                })
                                .collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(&self.picker_scroll)
                    .w_full()
                    .h(list_height.min(height))
                    .min_h_0()
                    .pt(px(PICKER_LIST_TOP)),
                );
        } else if let Some(empty) = empty {
            body = body.child(
                div()
                    .px(px(24.))
                    .pt(px(24.))
                    .pb(px(16.))
                    .text_size(px(16.))
                    .child(empty.title)
                    .when(!empty.detail.is_empty(), |body| {
                        body.child(
                            div()
                                .mt(px(8.))
                                .text_size(px(14.))
                                .text_color(theme.muted)
                                .child(empty.detail),
                        )
                    }),
            );
        }
        let submission_error = self.submission_error();
        if let Some(error) =
            submission_error.or(self.catalog_requests.playlist_choices_error.as_deref())
        {
            body = body.child(
                div()
                    .pt(px(7.))
                    .border_t_1()
                    .border_color(divider)
                    .px(px(24.))
                    .flex_shrink_0()
                    .text_size(px(14.))
                    .text_color(theme.muted)
                    .line_height(px(18.))
                    .child(
                        pages::error_message(error, theme)
                            .line_clamp(2)
                            .text_ellipsis(),
                    ),
            );
            if submission_error.is_none() {
                body = body.child(
                    self.confirm_button("retry-playlist-choices", "Retry", 0xf1f1f1)
                        .absolute()
                        .bottom(px(17.))
                        .left(px(8.))
                        .on_click(cx.listener(|view, _, _, cx| view.refresh_playlist_choices(cx))),
                );
            }
        }
        body = body.child(
            div()
                .id("create-from-picker")
                .role(Role::Button)
                .aria_label("New playlist")
                .keyboard_control(theme)
                .absolute()
                .bottom(px(17.))
                .right(px(17.))
                .h(px(36.))
                .pl(px(12.))
                .pr(px(16.))
                .flex()
                .items_center()
                .gap(px(6.))
                .rounded_full()
                .bg(rgb(0xf1f1f1))
                .text_color(rgb(0x0f0f0f))
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .hover(|button| button.bg(rgb(0xd9d9d9)))
                .child(icon("plus", 24., rgb(0x0f0f0f).into()))
                .child("New playlist")
                .on_click(cx.listener(|view, _, window, cx| {
                    let Some(Overlay::PlaylistPicker { tracks }) = view.overlay_kind() else {
                        return;
                    };
                    let video_ids = tracks.iter().map(|track| track.id.clone()).collect();
                    view.playlist_form(false, video_ids, window, cx);
                })),
        );
        self.backdrop("Save to playlist", body.into_any_element(), cx)
    }
}

#[derive(Clone)]
pub(in crate::app) enum ToastAction {
    RetryCaptions {
        track_id: u64,
    },
    AddDuplicate {
        id: String,
        tracks: SharedTracks,
    },
    UnhideArtist {
        artist: String,
        toggle: ArtistRecommendations,
    },
    RestoreCard {
        undo: DismissalUndo,
        card: Box<HomeCard>,
    },
    RestoreOrder {
        earlier: SharedTracks,
        radio_shuffle: Option<RadioShuffle>,
    },
    RestoreQueue {
        previous: Box<crate::library::Queue>,
        position: f64,
        measured_duration: Option<(String, f64)>,
    },
}

impl ToastAction {
    fn label(&self) -> &'static str {
        match self {
            Self::RetryCaptions { .. } => "Retry",
            Self::AddDuplicate { .. } => "Add anyway",
            Self::UnhideArtist { .. }
            | Self::RestoreCard { .. }
            | Self::RestoreOrder { .. }
            | Self::RestoreQueue { .. } => "Undo",
        }
    }
}

pub(in crate::app) struct Toast {
    id: u64,
    pub(in crate::app) text: SharedString,
    pub(in crate::app) action: Option<ToastAction>,
    pub(in crate::app) edit_error_for: Option<String>,
    shadow: BoxShadow,
    closing: bool,
    _dismiss: Task<()>,
}

impl Toast {
    /// The toast sits 12 px above the player bar, or 16 px from the corner when idle.
    pub(in crate::app) fn render(
        &self,
        player_height: f32,
        width: f32,
        theme: Theme,
        music: &WeakEntity<Music>,
    ) -> impl IntoElement {
        let margin = if player_height > 0. { 12. } else { 16. };
        let bottom = player_height + margin;
        let max_width = (width - 2. * margin).max(0.);
        let closing = self.closing;
        // The error details must be hoverable even while the message fades in.
        let slide = if self.edit_error_for.is_some() {
            0.
        } else {
            100.
        };
        let name = if closing { "toast-closing" } else { "toast" };
        let action = self.action.as_ref().map(ToastAction::label);
        let has_action = action.is_some();
        let action_music = music.clone();
        let close_music = music.clone();
        let surface: Hsla = rgb(0xf1f1f1).into();
        div()
            .absolute()
            .block_mouse_except_scroll()
            .left(px(margin))
            .min_w(px(288.0_f32.min(max_width)))
            .max_w(px(max_width))
            .min_h(px(48.))
            .pl(px(24.))
            .pr(px(if has_action { 14. } else { 24. }))
            .py(px(10.))
            .flex()
            .items_center()
            .gap(px(20.))
            .rounded(px(8.))
            .bg(rgb(0xf1f1f1))
            .shadow(vec![self.shadow.clone()])
            .text_color(rgb(0x0f0f0f))
            .text_size(px(14.))
            .line_height(px(20.))
            .child(Music::video_cover_slot_canvas(
                VideoCoverSlot::Toast,
                music.clone(),
            ))
            .child(
                if self.edit_error_for.is_some() {
                    super::pages::error_message(&self.text, theme).flex_1()
                } else {
                    div()
                        .id("toast-message")
                        .role(Role::Status)
                        .aria_label(self.text.clone())
                        .announced(Live::Polite)
                        .flex_1()
                        .min_w_0()
                        .child(self.text.clone())
                }
                // The message was already read out when it slid in.
                .when(closing, |message| message.announced(Live::Off)),
            )
            .when_some(action, |toast, action| {
                toast.child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(12.))
                        .child(
                            div()
                                .id("toast-action")
                                .role(Role::Button)
                                .aria_label(action)
                                .when(!closing, |btn| btn.keyboard_control_on(theme, surface))
                                .px(px(6.))
                                .py(px(4.))
                                .rounded(px(4.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0x065fd4))
                                .cursor_pointer()
                                .hover(|btn| btn.bg(gpui::black().opacity(0.06)))
                                .active(|btn| btn.bg(gpui::black().opacity(0.12)))
                                .child(action)
                                .on_click(move |_, _, cx| {
                                    if closing {
                                        return;
                                    }
                                    let _ = action_music.update(cx, |view, cx| {
                                        view.run_toast_action(cx);
                                    });
                                }),
                        )
                        .child(
                            div()
                                .id("toast-close")
                                .when(!closing, |btn| btn.keyboard_control_on(theme, surface))
                                .role(Role::Button)
                                .aria_label("Dismiss")
                                .size(px(28.))
                                .rounded_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(|btn| btn.bg(gpui::black().opacity(0.08)))
                                .active(|btn| btn.bg(gpui::black().opacity(0.14)))
                                .child(icon("close", 20., rgb(0x0f0f0f).into()))
                                .on_click(move |_, _, cx| {
                                    if closing {
                                        return;
                                    }
                                    let _ = close_music.update(cx, |view, cx| {
                                        view.dismiss_toast(cx);
                                    });
                                }),
                        ),
                )
            })
            .with_animation(
                ElementId::NamedInteger(name.into(), self.id),
                Animation::new(TOAST_SLIDE).with_easing(ease_in_out),
                move |toast, delta| {
                    let shown = if closing { 1. - delta } else { delta };
                    toast
                        .opacity(shown)
                        .bottom(px(bottom - slide * (1. - shown)))
                },
            )
    }
}

/// On music.youtube.com a toast without an action button closes three seconds after it opens
/// (its paper toast's `duration` is 3000); an actionable toast stays longer so the user can click it.
const TOAST_DURATION: Duration = Duration::from_secs(3);
const TOAST_ACTION_DURATION: Duration = Duration::from_secs(10);
const TOAST_SLIDE: Duration = Duration::from_millis(300);
/// The web's `--ytmusic-playlist-item-height`.
const PICKER_ROW: f32 = 64.;
const PICKER_COVER: f32 = 44.;
/// Recent card size matching YouTube Music's four-up Save to playlist shelf.
const PICKER_RECENT_COVER: f32 = 72.;
/// The gap above the first playlist.
const PICKER_LIST_TOP: f32 = 7.;
/// Space reserved below the list for the New playlist button.
const PICKER_FOOTER: f32 = 64.;
/// Enough covers to fill the dialog's first screen.
const PICKER_PREFETCH: usize = 8;

/// The song menu's width on music.youtube.com, including its 1 px border.
const MENU_WIDTH: f32 = 242.;

/// Focus the control that opened a dialog, menu or popover if the last frame rendered it
/// inside `scope`. When the opener has gone, such as a removed row, focus `scope` itself.
pub(in crate::app) fn return_focus(
    opener: Option<FocusHandle>,
    scope: &FocusHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let opener = opener.filter(|opener| scope.contains(opener, window));
    window.focus(opener.as_ref().unwrap_or(scope), cx);
}

#[derive(Clone, Copy)]
enum MenuTarget {
    /// The More button that opened the menu.
    Button(Bounds<Pixels>),
    /// Where a right-click opened it.
    Pointer(Point<Pixels>),
}

/// Place a menu the way music.youtube.com's dropdown does. It tries each spot in turn
/// and takes the first that fits the window: below a button, then above it, then beside
/// it; beside a right-click's pointer, then above it, then centered on it for a window
/// too narrow for either side. When none fits, it takes the spot that hides the least
/// of the menu and shortens the menu to the window, which then scrolls, so the menu
/// never covers its button or the pointer.
fn menu_bounds(target: MenuTarget, menu: Size<Pixels>, viewport: Size<Pixels>) -> Bounds<Pixels> {
    let gap = px(8.);
    let (w, h) = (menu.width, menu.height);
    let window = Bounds::new(Point::default(), viewport);
    if let MenuTarget::Button(button) = target
        && !window.intersects(&button)
    {
        return Bounds::new(point(gap, px(0.)), size(w, h.min(viewport.height)));
    }
    // Each spot is where the web weighs the menu, then where it draws it.
    let same = |origin: Point<Pixels>| (origin, origin);
    let spots = match target {
        MenuTarget::Button(b) => vec![
            same(point(b.left(), b.bottom() + gap)),
            same(point(b.right() - w, b.bottom() + gap)),
            same(point(b.left(), b.top() - gap - h)),
            same(point(b.right() - w, b.top() - gap - h)),
            same(point(b.right() + gap, b.top())),
            same(point(b.left() - gap - w, b.top())),
            same(point(b.right() + gap, b.bottom() - h)),
            same(point(b.left() - gap - w, b.bottom() - h)),
        ],
        MenuTarget::Pointer(p) => {
            // The web sees the pointer in whole pixels. Between pixels, float error and a
            // sub-pixel overflow would break the ties it breaks by order.
            // A resize can leave the original click outside the window.
            let p = point(p.x.round(), p.y.round()).clamp(&window.origin, &window.bottom_right());
            vec![
                same(point(p.x + gap, p.y)),
                same(point(p.x - gap - w, p.y)),
                // Above and to the right, the web draws the menu 8 px further up and left.
                (point(p.x + gap, p.y - h), point(p.x, p.y - gap - h)),
                same(point(p.x - gap - w, p.y - h)),
                same(point(p.x - w / 2., p.y + gap)),
                same(point(p.x - w / 2., p.y - gap - h)),
            ]
        }
    };
    // Measure from the menu's origin so fractional button positions don't
    // change the area of a fully visible menu and break ties between spots.
    let bounds = Bounds::new(Point::default(), menu);
    let hidden = |origin: Point<Pixels>| {
        let shown = bounds.intersect(&(window - origin)).size;
        f32::from(w) * f32::from(h) - f32::from(shown.width) * f32::from(shown.height)
    };
    let (_, origin) = spots
        .into_iter()
        .min_by(|a, b| hidden(a.0).total_cmp(&hidden(b.0)))
        .unwrap_or_default();
    let top = origin.y.max(px(0.));
    let bottom = (origin.y + h).min(viewport.height);
    Bounds::new(
        point(
            origin.x.clamp(px(0.), (viewport.width - w).max(px(0.))),
            top,
        ),
        size(w, (bottom - top).max(px(0.))),
    )
}

pub(in crate::app) fn playlist_move_targets<T: Borrow<Item>>(
    rows: &[T],
    index: usize,
    has_more: bool,
) -> [Option<Option<&str>>; 2] {
    fn track<T: Borrow<Item>>(item: &T) -> Option<&Track> {
        match item.borrow() {
            Item::Track(track) => Some(track),
            _ => None,
        }
    }
    let Some((before, [current, after @ ..])) = rows.split_at_checked(index) else {
        return [None, None];
    };
    if track(current).is_none() {
        return [None, None];
    }

    let up = before
        .iter()
        .rev()
        .find_map(track)
        .and_then(|track| track.details.set_video_id.as_deref())
        .map(Some);
    let mut following = after.iter().filter_map(track);
    let down = match (following.next(), following.next()) {
        (Some(_), Some(successor)) => successor.details.set_video_id.as_deref().map(Some),
        (Some(_), None) if !has_more => Some(None),
        _ => None,
    };
    [up, down]
}

fn dialog_error(error: &str) -> Stateful<Div> {
    div()
        .id("dialog-error")
        .role(Role::Alert)
        .aria_label(error.to_owned())
        .announced(Live::Assertive)
        .mt(px(12.))
        .text_color(rgb(0xf1a6ae))
        .child(error.to_owned())
}

pub(in crate::app) fn already_added_text(songs: usize) -> &'static str {
    if songs > 1 {
        "Some of these tracks are already in the playlist"
    } else {
        "This track is already in the playlist"
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CollectionAction {
    ShufflePlay,
    Find(&'static str),
    StartMix,
    PlayNext,
    AddToQueue,
    SaveLibrary(&'static str),
    SaveToPlaylist,
    GoToArtist,
    Share,
    Recommendations { hidden: bool },
}

#[derive(Clone, Copy, Debug, Default)]
struct CollectionMenuPlace {
    local_likes: bool,
    artist_header: bool,
    header: bool,
    owned: bool,
    podcast_header: bool,
    /// A row of search results, where the web leaves Subscribe out of artist and
    /// profile menus.
    search_row: bool,
    has_artist: bool,
    saved: bool,
    /// Whether the artist on screen is hidden from recommendations, when YouTube offers the choice.
    recommendations_hidden: Option<bool>,
}

fn collection_actions(
    collection: &Collection,
    place: CollectionMenuPlace,
) -> Vec<CollectionAction> {
    use CollectionAction::*;
    if place.local_likes {
        return vec![PlayNext, AddToQueue];
    }
    if place.artist_header {
        // Shuffle, Mix and Subscribe sit beside the artist header menu.
        return [Share]
            .into_iter()
            .chain(
                place
                    .recommendations_hidden
                    .map(|hidden| Recommendations { hidden }),
            )
            .collect();
    }
    if place.podcast_header {
        return vec![
            Find("Find in show"),
            SaveLibrary(if place.saved {
                "Remove from library"
            } else {
                "Save to library"
            }),
            Share,
        ];
    }
    let album = collection.id.starts_with("MPRE");
    let playlist = collection.id.starts_with("VL");
    let mut actions = Vec::new();
    if collection.details.playlist_shuffle.is_none()
        && PlaybackQuery::collection(collection, PlaybackOrder::Shuffled).is_some()
    {
        actions.push(ShufflePlay);
    }
    if place.header && playlist {
        actions.push(Find("Find in playlist"));
    }
    if PlaybackQuery::mix(collection).is_some() {
        actions.push(StartMix);
    }
    // An album with nothing to play yet, or nothing here, offers only its mix.
    let plays = (album || playlist)
        && (collection.details.shuffle.is_some() || collection.details.mix.is_none());
    if plays {
        actions.push(PlayNext);
        actions.push(AddToQueue);
    }
    let channel = collection.id.starts_with("UC");
    let owned = place.owned || collection.details.editable;
    if !place.header && !owned && !(channel && place.search_row) {
        let label = if channel {
            if place.saved {
                "Unsubscribe"
            } else {
                "Subscribe"
            }
        } else if collection.details.upcoming {
            if place.saved { "Pre-saved" } else { "Pre-save" }
        } else if album {
            if place.saved {
                "Remove album from library"
            } else {
                "Save album to library"
            }
        } else if playlist {
            if place.saved {
                "Remove playlist from library"
            } else {
                "Save playlist to library"
            }
        } else if place.saved {
            "Remove from library"
        } else {
            "Save to library"
        };
        actions.push(SaveLibrary(label));
    }
    if plays {
        actions.push(SaveToPlaylist);
    }
    if album && place.has_artist {
        actions.push(GoToArtist);
    }
    actions.push(Share);
    actions
}

/// The line boxes a link's text covers in `layout`, one per line it wraps onto, as the
/// web draws a focus ring around each.
fn link_fragments(
    layout: &TextLayout,
    text: &str,
    range: std::ops::Range<usize>,
) -> Vec<Bounds<Pixels>> {
    let line_height = layout.line_height();
    let left = layout.bounds().left();
    let mut fragments: Vec<Bounds<Pixels>> = Vec::new();
    let ends = text
        .get(range.clone())
        .into_iter()
        .flat_map(|link| link.char_indices().map(|(offset, _)| offset).skip(1))
        .map(|offset| range.start + offset)
        .chain([range.end]);
    let Some(mut start) = layout.position_for_index(range.start) else {
        return fragments;
    };
    let mut end = start;
    // GPUI places a wrap point at the end of the line before it, so the first character
    // after a wrap is the first position on the new line.
    for position in ends.filter_map(|index| layout.position_for_index(index)) {
        if position.y != end.y {
            fragments.push(Bounds::from_corners(
                start,
                end + point(px(0.), line_height),
            ));
            start = point(left, position.y);
        }
        end = position;
    }
    fragments.push(Bounds::from_corners(
        start,
        end + point(px(0.), line_height),
    ));
    fragments.retain(|fragment| fragment.size.width > px(0.));
    fragments
}

#[cfg(test)]
mod tests {
    use super::{
        CollectionAction::*, CollectionMenuPlace, MENU_WIDTH, MenuTarget, already_added_text,
        collection_actions, menu_bounds,
    };
    use crate::catalog::{Collection, CollectionDetails, PlaylistTarget};
    use std::sync::Arc;

    fn target(id: &str) -> Option<Arc<PlaylistTarget>> {
        PlaylistTarget::from_navigation(&serde_json::json!({
            "watchPlaylistEndpoint": { "playlistId": id }
        }))
        .map(Arc::new)
    }

    fn collection(id: &str) -> Collection {
        Collection {
            id: id.into(),
            title: String::new(),
            subtitle: String::new(),
            thumbnail: None,
            details: CollectionDetails {
                play: target("OLAK5uy_play"),
                shuffle: target("OLAK5uy_shuffle"),
                mix: target("RDAMPL"),
                ..Default::default()
            },
        }
    }

    #[test]
    fn collection_menus_match_web_order_and_labels() {
        assert_eq!(
            collection_actions(
                &collection("UC-J-KZfRV8c13fOCkhXdLiQ"),
                CollectionMenuPlace {
                    artist_header: true,
                    ..Default::default()
                }
            ),
            [Share]
        );
        assert_eq!(
            collection_actions(
                &collection("MPREb_album"),
                CollectionMenuPlace {
                    has_artist: true,
                    ..Default::default()
                }
            ),
            [
                ShufflePlay,
                StartMix,
                PlayNext,
                AddToQueue,
                SaveLibrary("Save album to library"),
                SaveToPlaylist,
                GoToArtist,
                Share,
            ]
        );
        assert_eq!(
            collection_actions(
                &collection("VLRDCLAK5uy_playlist"),
                CollectionMenuPlace::default()
            ),
            [
                ShufflePlay,
                StartMix,
                PlayNext,
                AddToQueue,
                SaveLibrary("Save playlist to library"),
                SaveToPlaylist,
                Share,
            ]
        );
        assert_eq!(
            collection_actions(
                &collection("MPSPPLshow"),
                CollectionMenuPlace {
                    podcast_header: true,
                    ..Default::default()
                }
            ),
            [Find("Find in show"), SaveLibrary("Save to library"), Share,]
        );
        let mut upcoming = collection("MPREb_upcoming");
        upcoming.details = CollectionDetails {
            mix: upcoming.details.mix,
            upcoming: true,
            ..Default::default()
        };
        assert_eq!(
            collection_actions(&upcoming, CollectionMenuPlace::default()),
            [StartMix, SaveLibrary("Pre-save"), Share]
        );
        let artist = collection("UCwK2Grm574W1u-sBzLikldQ");
        assert_eq!(
            collection_actions(&artist, CollectionMenuPlace::default()),
            [ShufflePlay, StartMix, SaveLibrary("Subscribe"), Share]
        );
        assert_eq!(
            collection_actions(
                &artist,
                CollectionMenuPlace {
                    search_row: true,
                    ..Default::default()
                }
            ),
            [ShufflePlay, StartMix, Share]
        );
        let mut owned_playlist = collection("VLPLowned");
        owned_playlist.details.editable = true;
        assert_eq!(
            collection_actions(
                &owned_playlist,
                CollectionMenuPlace {
                    header: true,
                    owned: true,
                    ..Default::default()
                }
            ),
            [
                ShufflePlay,
                Find("Find in playlist"),
                StartMix,
                PlayNext,
                AddToQueue,
                SaveToPlaylist,
                Share,
            ]
        );
        assert_eq!(
            collection_actions(&owned_playlist, CollectionMenuPlace::default()),
            [
                ShufflePlay,
                StartMix,
                PlayNext,
                AddToQueue,
                SaveToPlaylist,
                Share,
            ]
        );
    }

    #[test]
    fn saving_several_songs_uses_plural_already_added_wording() {
        assert_eq!(
            already_added_text(1),
            "This track is already in the playlist"
        );
        assert_eq!(
            already_added_text(3),
            "Some of these tracks are already in the playlist"
        );
    }
    use gpui::{Bounds, point, px, size};

    /// Each case is a placement measured on music.youtube.com in a 1320x692 window.
    #[test]
    fn menus_open_where_the_web_opens_them() {
        let viewport = size(px(1320.), px(692.));
        let place = |target, items: f32| {
            let menu = size(px(MENU_WIDTH), px(34. + 48. * items));
            let placed = menu_bounds(target, menu, viewport);
            let [x, y, h] = [placed.origin.x, placed.origin.y, placed.size.height].map(f32::from);
            (x, y, h)
        };
        let button = |x: f32, y: f32| {
            MenuTarget::Button(Bounds::new(point(px(x), px(y)), size(px(40.), px(40.))))
        };
        let pointer = |x: f32, y: f32| MenuTarget::Pointer(point(px(x), px(y)));

        // Room below: below the button, left edges aligned.
        assert_eq!(place(button(400., 100.), 10.), (400., 148., 514.));
        // An album header button low on the page: above it.
        assert_eq!(place(button(559., 520.), 7.), (559., 142., 370.));
        // A search row's button at the right edge, low on the page: above, right edges aligned.
        assert_eq!(place(button(1178., 540.), 8.), (976., 114., 418.));
        // Too tall for above or below: beside the button, from its top.
        assert_eq!(place(button(1178., 140.), 10.), (928., 140., 514.));
        // Too tall for any spot: the one hiding least, cut to the window.
        assert_eq!(place(button(1178., 300.), 10.), (928., 300., 392.));
        assert_eq!(place(button(1178., 460.), 10.), (928., 0., 500.));

        // A right-click: beside the pointer, else above it, else to its left.
        assert_eq!(place(pointer(650., 120.), 10.), (658., 120., 514.));
        assert_eq!(place(pointer(650., 680.), 8.), (650., 254., 418.));
        assert_eq!(place(pointer(1150., 680.), 8.), (900., 262., 418.));
        assert_eq!(place(pointer(650., 330.), 10.), (658., 330., 362.));
        assert_eq!(place(pointer(650., 360.), 10.), (650., 0., 352.));
        assert_eq!(place(pointer(1150., 300.), 10.), (900., 300., 392.));
    }

    /// Measured on music.youtube.com in a 1280x800 window, with the pointer positions the
    /// app's X11 window reported for the same right-clicks.
    #[test]
    fn a_right_click_between_pixels_opens_the_menu_where_the_web_does() {
        let viewport = size(px(1280.), px(800.));
        let menu = size(px(MENU_WIDTH), px(418.));
        let place = |x: f32, y: f32| {
            let placed = menu_bounds(MenuTarget::Pointer(point(px(x), px(y))), menu, viewport);
            [placed.origin.x, placed.origin.y, placed.size.height].map(f32::from)
        };

        // Room on the right: to the right of the pointer, up to the window's edge.
        assert_eq!(place(900.01373, 160.00244), [908., 160., 418.]);
        assert_eq!(place(1030.0168, 312.0048), [1038., 312., 418.]);
        // No room on the right: to the left.
        assert_eq!(place(1100.0168, 312.0048), [850., 312., 418.]);
        // Near the bottom: above and to the right.
        assert_eq!(place(900.01373, 770.0118), [900., 344., 418.]);
        // As much room above as below: below, cut to the window.
        assert_eq!(place(900.01373, 400.0024), [908., 400., 400.]);
    }

    #[test]
    fn a_fractional_button_position_keeps_the_menu_aligned_to_its_left_edge() {
        let button = Bounds::new(point(px(897.1429), px(905.7143)), size(px(36.), px(36.)));
        let placed = menu_bounds(
            MenuTarget::Button(button),
            size(px(MENU_WIDTH), px(562.)),
            size(px(1600.), px(960.)),
        );
        assert_eq!(placed.left(), button.left());
    }

    #[test]
    fn shrinking_the_window_keeps_a_right_click_menu_in_view() {
        let window = Bounds::new(point(px(0.), px(0.)), size(px(850.), px(480.)));
        let click = MenuTarget::Pointer(point(px(1398.), px(770.)));
        for height in [322., 610.] {
            let placed = menu_bounds(click, size(px(MENU_WIDTH), px(height)), window.size);
            assert_eq!(placed.bottom(), window.bottom());
            assert!(placed.right() <= window.right());
            assert_eq!(placed.size.height, px(height).min(window.size.height));
        }
    }

    /// Measured on music.youtube.com in a 360x480 window, too narrow for a 242 px menu
    /// on either side of most of a row.
    #[test]
    fn narrow_windows_center_a_right_click_menu_on_the_pointer() {
        let viewport = size(px(360.), px(480.));
        let place = |x: f32, y: f32| {
            let menu = size(px(MENU_WIDTH), px(514.));
            let placed = menu_bounds(MenuTarget::Pointer(point(px(x), px(y))), menu, viewport);
            let [x, y, h] = [placed.origin.x, placed.origin.y, placed.size.height].map(f32::from);
            (x, y, h)
        };

        // Room on the right or the left still wins.
        assert_eq!(place(40., 245.), (40., 0., 237.));
        assert_eq!(place(250., 245.), (0., 0., 245.));
        assert_eq!(place(40., 124.), (48., 124., 356.));
        // Neither side fits: centered, 8 px above or below the pointer.
        assert_eq!(place(150., 245.), (29., 0., 237.));
        assert_eq!(place(200., 245.), (79., 0., 237.));
        assert_eq!(place(150., 124.), (29., 132., 348.));
    }
}
