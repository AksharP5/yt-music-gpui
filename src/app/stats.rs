//! Stats for nerds: what mpv reports about the playing song, over the player like the web's
//! panel over its video.

use super::*;
use crate::player::PlaybackStats;

/// Like the web, the panel sits 10 px into the corner of the picture.
const INSET: f32 = 10.;

/// Its own view, so a reading each second redraws only the panel, not the page under it.
pub(super) struct StatsView {
    music: WeakEntity<Music>,
    stats: Option<PlaybackStats>,
    /// The top left of the page, from the window's last layout, for when no picture shows.
    pub(super) page_origin: Point<Pixels>,
}

impl StatsView {
    #[cfg(all(test, unix))]
    pub(super) fn shows_video(&self, playing: Option<u64>) -> bool {
        rows(None, playing, self.stats.as_ref())
            .iter()
            .any(|(label, _)| *label == "Video")
    }

    pub(super) fn new(music: WeakEntity<Music>) -> Self {
        Self {
            music,
            stats: None,
            page_origin: Point::default(),
        }
    }
}

/// The rows the panel shows: the song's ID, then mpv's values while they still describe it.
fn rows(
    video_id: Option<&str>,
    playing: Option<u64>,
    stats: Option<&PlaybackStats>,
) -> Vec<(&'static str, String)> {
    video_id
        .map(|id| ("Video ID", id.to_owned()))
        .into_iter()
        .chain(
            stats
                .filter(|stats| Some(stats.track_id) == playing)
                .map(PlaybackStats::rows)
                .unwrap_or_default(),
        )
        .collect()
}

impl Music {
    pub(in crate::app) fn toggle_stats(&mut self, cx: &mut Context<Self>) {
        self.stats_open = !self.stats_open;
        self.sync_stats(cx);
        // The page draws the marker for the picture's corner only while the panel is open.
        self.content_view.update(cx, |_, cx| cx.notify());
        cx.notify();
    }

    pub(in crate::app) fn sync_stats(&mut self, cx: &mut Context<Self>) {
        // The panel's own close button runs this while the panel is updating, so the last
        // song's reading goes when it opens again.
        let visible = self.stats_open && self.window_visible;
        if visible {
            self.stats_view.update(cx, |view, _| view.stats = None);
        }
        self.player_command(|player| player.set_stats(visible));
    }

    pub(in crate::app) fn show_stats(&mut self, stats: Box<PlaybackStats>, cx: &mut Context<Self>) {
        if !self.stats_open || !self.window_visible {
            return;
        }
        self.stats_view.update(cx, |view, cx| {
            if view.stats.as_ref() != Some(&*stats) {
                view.stats = Some(*stats);
                cx.notify();
            }
        });
    }

    /// Marks where the player page draws the song's picture, for the panel's corner. A move
    /// redraws the panel on the next frame, since it laid out before the page did.
    pub(in crate::app) fn stats_picture(&self) -> Option<Canvas<()>> {
        if !self.stats_open {
            return None;
        }
        let picture = self.player_page.stats_picture.clone();
        let panel = self.stats_view.downgrade();
        Some(
            canvas(
                move |bounds, window, _| {
                    if picture.replace(Some(bounds)) != Some(bounds) {
                        let panel = panel.clone();
                        window.on_next_frame(move |_, cx| {
                            let _ = panel.update(cx, |_, cx| cx.notify());
                        });
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full(),
        )
    }
}

impl Render for StatsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(music) = self.music.upgrade() else {
            return div().into_any_element();
        };
        let music = music.read(cx);
        let current = music.library.queue.current();
        let on_page = music.player_open && current.is_some() && music.player_slide.is_none();
        let origin = on_page
            .then(|| music.player_page.stats_picture.get())
            .flatten()
            .map_or(self.page_origin, |picture| picture.origin);
        // X11 and Windows cut the panel out of the video they draw above the window, so
        // what shows through it there is the window's own black, not the video.
        let background = if music
            .video
            .as_ref()
            .is_some_and(VideoAttachment::uses_cutouts)
        {
            Hsla::from(rgb(0x161616))
        } else {
            Hsla::from(rgb(0x1c1c1c)).opacity(0.8)
        };
        let rows = rows(
            current.map(|track| track.id.as_str()),
            music.active_id,
            self.stats.as_ref(),
        );
        div()
            .absolute()
            .left(origin.x + px(INSET))
            .top(origin.y + px(INSET))
            .on_children_prepainted(music.covers_video())
            .child(
                div()
                    .id("stats-for-nerds")
                    .role(Role::Group)
                    .aria_label("Stats for nerds")
                    .occlude()
                    .relative()
                    .min_w(px(300.))
                    .py(px(6.))
                    .pl(px(10.))
                    .pr(px(36.))
                    .bg(background)
                    .text_color(gpui::white())
                    .text_size(px(11.))
                    .line_height(px(16.))
                    .font_family("Roboto Mono")
                    .font_weight(FontWeight::BOLD)
                    .children(rows.into_iter().map(|(label, value)| {
                        div()
                            .flex()
                            .child(
                                div()
                                    .w(px(124.))
                                    .flex_shrink_0()
                                    .text_color(gpui::white().opacity(0.7))
                                    .child(label),
                            )
                            .child(value)
                    }))
                    .child(
                        div()
                            .id("close-stats-for-nerds")
                            .role(Role::Button)
                            .aria_label("Close")
                            .keyboard_control(music.theme)
                            .absolute()
                            .top(px(6.))
                            .right(px(6.))
                            .cursor_pointer()
                            .child("[X]")
                            .on_click(cx.listener(|view, _, _, cx| {
                                let _ = view.music.update(cx, |music, cx| music.toggle_stats(cx));
                            })),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::rows;
    use crate::player::PlaybackStats;
    use serde_json::json;

    #[test]
    fn a_new_song_shows_only_its_id_until_mpv_reads_it() {
        let reading = PlaybackStats::read(1, |name| {
            (name == "audio-codec-name").then(|| json!("opus"))
        });
        assert_eq!(
            rows(Some("TUVcZfQe-Kw"), Some(1), Some(&reading)),
            [
                ("Video ID", "TUVcZfQe-Kw".to_owned()),
                ("Audio codec", "opus".to_owned()),
            ]
        );
        assert_eq!(
            rows(Some("kTJczUoc26U"), Some(2), Some(&reading)),
            [("Video ID", "kTJczUoc26U".to_owned())]
        );
    }
}
