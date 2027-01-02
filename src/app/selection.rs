//! Selected album and playlist songs and the web's toolbar that acts on them.

use super::*;

/// The toolbar's size and colors, measured from music.youtube.com.
const BAR_WIDTH: f32 = 398.;
const BAR_BOTTOM: f32 = 32.;
const BAR_HEIGHT: f32 = 72.;
pub(super) const BAR_CLEARANCE: f32 = BAR_BOTTOM + BAR_HEIGHT;
const BAR_EDGE: u32 = 0x484848;
const BAR_FILL: u32 = 0x212121;
const CHECKBOX: u32 = 0xaaaaaa;

/// Minimum inset on each side when the window is narrower than [`BAR_WIDTH`].
const BAR_MARGIN: f32 = 8.;

fn bar_layout(viewport_width: f32) -> (f32, f32) {
    let width = BAR_WIDTH.min((viewport_width - 2. * BAR_MARGIN).max(0.));
    let left = ((viewport_width - width) / 2.).max(0.);
    (left, width)
}

impl Music {
    pub(in crate::app) fn is_selected(&self, track: &Track) -> bool {
        self.selected_songs
            .iter()
            .any(|selected| selected.same_playlist_entry(track))
    }

    pub(in crate::app) fn reveal_above_selection_bar(&self, bottom: Pixels) {
        let list = &self.detail_list.state;
        let covered = bottom + px(BAR_CLEARANCE) - list.viewport_bounds().bottom();
        if covered > px(0.) {
            list.scroll_by(covered);
        }
    }

    pub(in crate::app) fn toggle_row_selection(
        &mut self,
        index: usize,
        bottom: Pixels,
        cx: &mut Context<Self>,
    ) {
        let Some(track) = self.row_item(index).and_then(Row::playable_track).cloned() else {
            return;
        };
        if self.selected_songs.is_empty() {
            self.reveal_above_selection_bar(bottom);
        }
        self.toggle_selected(&track, cx);
    }

    pub(in crate::app) fn toggle_selected(&mut self, track: &Track, cx: &mut Context<Self>) {
        let before = self.selected_songs.len();
        self.selected_songs
            .retain(|selected| !selected.same_playlist_entry(track));
        if self.selected_songs.len() == before {
            self.selected_songs.push(track.clone());
        }
        cx.notify();
    }

    pub(in crate::app) fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if !self.selected_songs.is_empty() {
            self.selected_songs.clear();
            cx.notify();
        }
    }

    /// The 20px box drawn inside a row's 24px checkbox target.
    pub(in crate::app) fn checkbox(&self, checked: bool) -> Div {
        let color = rgb(CHECKBOX);
        div()
            .size(px(20.))
            .rounded(px(2.))
            .flex()
            .items_center()
            .justify_center()
            .when(checked, |checkbox| {
                // The web cuts the tick out of the box, so it takes the selected row's color.
                checkbox.bg(color).child(icon(
                    "check",
                    16.,
                    self.theme.bg.blend(gpui::white().opacity(0.2)),
                ))
            })
            .when(!checked, |checkbox| checkbox.border_2().border_color(color))
    }

    /// Takes the selection for an action, which ends selecting like the web.
    fn take_selection(&mut self) -> Vec<Track> {
        std::mem::take(&mut self.selected_songs)
    }

    fn songs(count: usize) -> String {
        if count == 1 {
            "1 song".into()
        } else {
            format!("{count} songs")
        }
    }

    fn save_selection(
        &mut self,
        anchor: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.account.is_none() {
            self.open_sign_in_prompt(SignInPrompt::SaveToPlaylist, window, cx);
            if let Some(bounds) = anchor
                && let Some(overlay) = &mut self.overlay
            {
                overlay.placement = Some(OverlayPlacement::Button(bounds));
            }
            return;
        }
        let tracks = self.take_selection();
        self.playlist_picker(tracks, window, cx);
    }

    fn play_selection_next(&mut self, cx: &mut Context<Self>) {
        let tracks = self.take_selection();
        let toast = format!("{} will play next", Self::songs(tracks.len()));
        self.add_to_queue(QueuePlace::Next, tracks, cx);
        self.show_toast(toast, cx);
    }

    fn queue_selection(&mut self, cx: &mut Context<Self>) {
        let tracks = self.take_selection();
        let toast = format!("{} added to queue", Self::songs(tracks.len()));
        self.add_to_queue(QueuePlace::End, tracks, cx);
        self.show_toast(toast, cx);
    }

    /// Takes the selected songs out of the playlist being shown, when it can be edited.
    fn selection_removal(&self) -> Option<Mutation> {
        if self.account.is_none() || !self.page.editable {
            return None;
        }
        Some(Mutation::RemoveFromPlaylist {
            id: self.route.collection_browse_id(true)?.to_owned(),
            entries: self
                .selected_songs
                .iter()
                .map(PlaylistEntry::of)
                .collect::<Option<_>>()?,
        })
    }

    pub(in crate::app) fn remove_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(removal) = self.selection_removal()
            && self.mutate(removal, cx)
        {
            self.clear_selection(cx);
        }
    }

    /// The toolbar's More actions menu.
    pub(in crate::app) fn selection_actions(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let mut actions = vec![
            self.menu_action(
                "menu-playlist",
                "Save to playlist",
                cx,
                |view, window, cx| view.save_selection(None, window, cx),
            ),
            self.menu_action("menu-next", "Play next", cx, |view, _, cx| {
                view.play_selection_next(cx)
            }),
            self.menu_action("menu-enqueue", "Add to queue", cx, |view, _, cx| {
                view.queue_selection(cx)
            }),
        ];
        if self.selection_removal().is_some() {
            actions.push(self.menu_action(
                "menu-remove-occurrence",
                "Remove from playlist",
                cx,
                |view, _, cx| view.remove_selection(cx),
            ));
        }
        actions
    }

    /// The web's toolbar, centered 32px above the bottom of the page:
    /// dismiss, the count, Save to playlist, Play next and More actions.
    pub(in crate::app) fn selection_bar(
        &self,
        bottom: f32,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.selected_songs.is_empty()
            || (self.player_open && self.library.queue.current().is_some())
            || self.video_fullscreen.is_active()
        {
            return None;
        }
        let theme = self.theme;
        let (left, bar_width) = bar_layout(width);
        let compact = bar_width < BAR_WIDTH;
        let padding = if compact { 12. } else { 20. };
        let next_gap = if compact { 4. } else { 8. };
        let more_gap = if compact { 8. } else { 28. };
        let save_bounds = HintAnchor::default();
        let measured = save_bounds.clone();
        let action = |id: &'static str, glyph: &'static str, label: &'static str| {
            tinted_button(id, glyph, label, theme.text, theme)
                .size(px(40.))
                .flex_shrink_0()
        };
        let count: SharedString = format!("{} selected", self.selected_songs.len()).into();
        Some(
            div()
                .id("selection-bar")
                .role(Role::Toolbar)
                .aria_label(count.clone())
                .absolute()
                .bottom(px(bottom + BAR_BOTTOM))
                .left(px(left))
                .w(px(bar_width))
                .p(px(1.))
                .rounded(px(3.))
                .bg(rgb(BAR_EDGE))
                .shadow(vec![
                    BoxShadow::new(px(0.), px(16.), gpui::black().opacity(0.14))
                        .blur_radius(px(24.))
                        .spread_radius(px(2.)),
                ])
                .occlude()
                .child(
                    div()
                        .h(px(BAR_HEIGHT - 2.))
                        .px(px(padding))
                        .rounded(px(2.))
                        .bg(rgb(BAR_FILL))
                        .flex()
                        .items_center()
                        .child(
                            tinted_button(
                                "selection-dismiss",
                                "close",
                                "Clear selection",
                                rgb(CHECKBOX),
                                theme,
                            )
                            .size(px(40.))
                            .flex_shrink_0()
                            .on_click(cx.listener(|view, _, _, cx| view.clear_selection(cx))),
                        )
                        .child(
                            div()
                                .ml(px(if compact { 8. } else { 9. }))
                                .flex_1()
                                .min_w_0()
                                .one_line()
                                .text_size(px(16.))
                                .line_height(px(22.))
                                .child(count),
                        )
                        .child(
                            action("selection-save", "save-playlist", "Save to playlist")
                                .when(self.account.is_none(), |button| {
                                    button.relative().child(
                                        canvas(
                                            move |bounds, _, _| measured.set(bounds),
                                            |_, _, _, _| {},
                                        )
                                        .absolute()
                                        .inset_0(),
                                    )
                                })
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.save_selection(Some(save_bounds.get()), window, cx)
                                })),
                        )
                        .child(
                            action("selection-next", "menu-play-next", "Play next")
                                .ml(px(next_gap))
                                .on_click(
                                    cx.listener(|view, _, _, cx| view.play_selection_next(cx)),
                                ),
                        )
                        .child(
                            self.menu_button("selection-more", cx, |view, window, cx| {
                                view.open_overlay(Overlay::Selection, window, cx);
                            })
                            .size(px(36.))
                            .flex_shrink_0()
                            .ml(px(more_gap)),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{BAR_WIDTH, bar_layout};
    use crate::catalog::Track;

    #[test]
    fn selection_bar_fits_within_the_narrowest_window_without_clipping() {
        let (left, width) = bar_layout(360.);
        assert_eq!(left, 8.);
        assert_eq!(width, 344.);

        let (wide_left, wide_width) = bar_layout(1280.);
        assert_eq!(wide_width, BAR_WIDTH);
        assert_eq!(wide_left, (1280. - BAR_WIDTH) / 2.);
    }

    #[test]
    fn a_playlists_repeated_song_is_selected_once_per_occurrence() {
        let occurrence = |set: &str| {
            let mut track = Track {
                id: "abcdefghijk".into(),
                title: "Dreams".into(),
                artist: "Fleetwood Mac".into(),
                album: None,
                duration: None,
                thumbnail: None,
                details: Default::default(),
            };
            track.details.set_video_id = Some(set.into());
            track
        };
        assert!(occurrence("first").same_playlist_entry(&occurrence("first")));
        assert!(!occurrence("first").same_playlist_entry(&occurrence("second")));
    }
}
