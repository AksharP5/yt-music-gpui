//! The `?` sheet, laid out as music.youtube.com's: Playback and Navigation in
//! the left column, General in the right. Below 936px the sections stack in one
//! column, and below 616px the sheet spans the window.

use super::*;
use crate::app::interaction::SHORTCUTS;

const COLUMN: f32 = 422.;
const GAP: f32 = 32.;
/// The single column the web stacks the sections in below 936px.
const STACKED_COLUMN: f32 = 480.;

impl Music {
    pub(in crate::app) fn shortcuts_dialog(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        let stacked = width < 936.;
        let section_size = if width < 616. { 18. } else { 20. };
        let section = |&(title, rows): &(&'static str, &[(&str, &str)])| {
            div()
                .child(
                    div()
                        .id(title)
                        .role(Role::Heading)
                        .aria_label(title)
                        .mb(px(16.))
                        .text_size(px(section_size))
                        .line_height(px(section_size + 8.))
                        .font_weight(FontWeight::BOLD)
                        .child(title),
                )
                .children(rows.iter().enumerate().map(|(index, (action, keys))| {
                    let keys = keys.replace("CTRL/CMD", crate::input::SHORTCUT_MODIFIER);
                    div()
                        .id((title, index))
                        .spoken(format!("{action}: {keys}"))
                        .py(px(8.))
                        .border_t_1()
                        .border_color(rgb(0x4e4e4e))
                        .flex()
                        .items_center()
                        .text_size(px(12.))
                        .child(
                            div()
                                .w(relative(0.3))
                                .mr(px(16.))
                                .flex_shrink_0()
                                .line_height(px(18.))
                                .text_color(rgb(0xaaaaaa))
                                // Like Chrome, wrap "queue/expanded" at a space, not after its slash.
                                .child(action.replace('/', "/\u{2060}")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .line_height(px(16.))
                                .font_family("Roboto Mono")
                                .font_weight(FontWeight::BOLD)
                                .child(keys),
                        )
                }))
        };
        let (left, right) = SHORTCUTS.split_at(2);
        let column = |sections: Vec<&(&'static str, &[(&str, &str)])>| {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(GAP))
                .children(sections.into_iter().map(section))
        };
        // Stacked, the sections keep the two columns' reading order: Playback,
        // General, Zoom, then Navigation.
        let columns = if stacked {
            div().child(column(
                left.iter()
                    .take(1)
                    .chain(right)
                    .chain(left.iter().skip(1))
                    .collect(),
            ))
        } else {
            div()
                .flex()
                .items_start()
                .gap(px(GAP))
                .child(column(left.iter().collect()))
                .child(column(right.iter().collect()))
        };
        // The web's sizes include its 1px border.
        let (sheet, title_size) = if width < 616. {
            (width, 20.)
        } else if stacked {
            (STACKED_COLUMN + 50., 20.)
        } else {
            (2. * COLUMN + GAP + 50., 24.)
        };
        let body = overlay_surface()
            .id("overlay-body")
            .w(px(sheet))
            .max_w(relative(if stacked { 1. } else { 0.95 }))
            .max_h(
                viewport.height
                    - self.dialog_margin(
                        viewport,
                        px(sheet).min(viewport.width * if stacked { 1. } else { 0.95 }),
                        px(24.),
                    ) * 2.,
            )
            .overflow_y_scroll()
            .track_scroll(&self.overlay_scroll)
            .p(px(24.))
            .rounded(px(3.))
            .bg(rgb(0x333333))
            .border_1()
            .border_color(gpui::white().opacity(0.1))
            .shadow(dialog_shadow())
            .child(
                div()
                    .mb(px(if stacked { 24. } else { 23. }))
                    .text_size(px(title_size))
                    .line_height(px(title_size * 1.2))
                    .font_weight(FontWeight::BOLD)
                    .child("Keyboard shortcuts"),
            )
            .child(columns);
        self.backdrop("Keyboard shortcuts", body.into_any_element(), cx)
    }
}
