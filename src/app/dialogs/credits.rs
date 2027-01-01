//! The Song credits dialog, laid out as music.youtube.com's.

use super::*;
use crate::song_text::Credits;

/// The web's dialog: 398 px wide, 24 px side padding, #212121.
const WIDTH: f32 = 398.;
const COVER: f32 = 72.;

impl Music {
    /// Song text opens only as this dialog: "Song credits" with the song's cover,
    /// title, artist and type, then the roles. It reads "Loading…" or the error
    /// until the credits arrive.
    pub(in crate::app) fn credits_dialog(
        &mut self,
        content: Option<&Result<SongText, String>>,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let viewport = window.viewport_size();
        let muted = gpui::white().opacity(0.7);
        let text_size = self.page_layout(window).text_size();
        let credits = match content {
            Some(Ok(SongText::Credits(credits))) => Some(credits),
            _ => None,
        };
        let title = credits.map_or("Song credits", |credits| credits.title.as_str());
        let mut body = overlay_surface()
            .id("overlay-body")
            .w(px(WIDTH))
            .max_h(
                viewport.height
                    - self.dialog_margin(viewport, px(WIDTH), viewport.height * 0.05) * 2.,
            )
            .overflow_y_scroll()
            .track_scroll(&self.overlay_scroll)
            .px(px(24.))
            .pb(px(24.))
            .rounded(px(12.))
            .bg(rgb(0x212121))
            .shadow(panel_shadow())
            .text_size(px(14.))
            .line_height(px(16.8))
            .child(
                div()
                    .h(px(60.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(16.))
                            .line_height(px(22.))
                            .text_color(rgb(0xaaaaaa))
                            .child(title.to_owned()),
                    )
                    .child(
                        self.dialog_dismiss("close-overlay", rgb(0xaaaaaa).into(), cx)
                            .size(px(36.))
                            .mr(px(-10.)),
                    ),
            );
        match content {
            None => body = body.child(div().text_color(muted).child(text!("Loading…"))),
            Some(Err(error)) => {
                body = body.child(div().text_color(muted).child(text!(error.clone())))
            }
            Some(Ok(_)) => {}
        }
        if let Some(Credits { song, sections, .. }) = credits {
            if let Some(song) = song {
                let cover = self.art(song.thumbnail.as_deref(), COVER, ArtworkShape::Square);
                body = body.child(
                    div()
                        .mt(px(13.))
                        .mb(px(27.))
                        .flex()
                        .items_center()
                        .gap(px(16.))
                        .child(cover)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .text_size(px(text_size))
                                .line_height(relative(1.2))
                                .child(
                                    div()
                                        .id("credits-title")
                                        .spoken(song.title.clone())
                                        .truncate()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(ClampedText::single_line(song.title.clone())),
                                )
                                .child(
                                    div()
                                        .id("credits-artist")
                                        .spoken(song.artist.clone())
                                        .truncate()
                                        .text_color(muted)
                                        .child(ClampedText::single_line(song.artist.clone())),
                                )
                                .child(
                                    div()
                                        .id("credits-detail")
                                        .spoken(song.detail.clone())
                                        .truncate()
                                        .text_color(muted)
                                        .child(ClampedText::single_line(song.detail.clone())),
                                ),
                        ),
                );
            }
            for (index, section) in sections.iter().enumerate() {
                body = body.child(
                    div()
                        .when(index > 0, |section| section.mt(px(27.)))
                        .child(
                            div()
                                .id(("credits-role", index))
                                .role(Role::Heading)
                                .aria_label(section.title.clone())
                                .font_weight(FontWeight::MEDIUM)
                                .child(section.title.clone()),
                        )
                        .child(
                            div()
                                .id(("credits-names", index))
                                .spoken(section.names.clone())
                                .mt(px(4.))
                                .text_size(px(text_size))
                                .line_height(px(20.))
                                .text_color(muted)
                                .child(wrapping_text(section.names.clone())),
                        ),
                );
            }
        }
        self.backdrop(title.to_owned(), body.into_any_element(), cx)
    }
}
