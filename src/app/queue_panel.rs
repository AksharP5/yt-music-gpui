//! Up next: the playing-from header, reorderable queue, and autoplay switch.

use super::*;
use crate::catalog::CreditRun;

/// A 56 px row plus its 1 px divider, as on music.youtube.com.
const ROW_HEIGHT: f32 = 57.;
/// Below 616 px the web's rows are 64 px, with 48 px art and no divider.
const PHONE_ROW_HEIGHT: f32 = 64.;
pub(super) const DEFAULT_HEADER: f32 = 132.;
const AUTOPLAY_LINE: f32 = 18.;
const COMPACT_SOURCE: f32 = 40.;
const COMPACT_FILTERS: f32 = 36.;
const COMPACT_HEADER: f32 = COMPACT_SOURCE + COMPACT_FILTERS;
const RETRY_HEIGHT: f32 = 28.;
const ERROR_LINES: usize = 5;
const ERROR_LINE_HEIGHT: f32 = 20.;
const ERROR_PADDING: f32 = 12.;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum QueueHeader {
    Full,
    Compact,
    Beside,
}

/// The web's grey for Up next's artists, durations and Autoplay description.
const SECONDARY: u32 = 0xaaaaaa;
/// The width the web's scrollbar takes from the rows when it is always shown. Its
/// `scrollbar-color` makes Chrome draw the platform's own scrollbar, which is 15 px wide;
/// an overlay takes no width.
const SCROLLBAR_GUTTER: f32 = 15.;
/// The web floats a dragged row as a copy 16 px wider than the rows, in this grey. The copy
/// starts at its content's natural width, 65 px, and floats as far left of the row as the
/// grab is into that width. A grab at 65 px or further right counts as the same fraction of
/// 65 px as of the row's width, so the copy jumps back right there, as it does on the web.
const FLOAT_NATURAL_WIDTH: f32 = 65.;
const FLOAT_EXTRA_WIDTH: f32 = 16.;
const FLOAT_BG: u32 = 0x212121;

/// The preview follows the pointer even when the list underneath is unchanged.
pub(super) struct DraggedRow(pub(super) WeakEntity<Music>);

impl Render for DraggedRow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self
            .0
            .update(cx, |view, cx| view.floating_queue_row(window, cx))
            .ok()
            .flatten()
        {
            Some(row) => row,
            None => {
                let _ = self.0.update(cx, |view, _| {
                    view.set_video_cover_slot(VideoCoverSlot::DraggedRow, None, window);
                });
                div().into_any_element()
            }
        }
    }
}

/// A queue row being dragged from `from`, previewed at `to` until it is dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) struct Reorder {
    pub(in crate::app) from: usize,
    pub(in crate::app) to: usize,
}

impl Reorder {
    /// The queue index shown at `row` while the dragged row previews at `to`.
    fn source(self, row: usize) -> usize {
        let Self { from, to } = self;
        match row {
            row if row == to => from,
            row if from < to && (from..to).contains(&row) => row + 1,
            row if to < from && (to + 1..=from).contains(&row) => row - 1,
            row => row,
        }
    }
}

enum UpNextRow {
    Queued(usize),
    AutoplayLabel,
    AutoplayChips,
    Autoplay(usize),
}

/// Up next's rows: the queued songs, then, while autoplay has songs or
/// filters, its label, its filters and its songs. Keyboard stops follow the
/// same order: each queued song's row and menu, each filter, then each
/// autoplay song, which has no menu button on the web.
#[derive(Clone, Copy)]
pub(in crate::app) struct UpNextLayout {
    queued: usize,
    chips: usize,
    autoplay: usize,
    autoplay_off: bool,
}

impl UpNextLayout {
    fn chip_rows(self) -> usize {
        usize::from(self.chips > 0)
    }

    pub(in crate::app) fn rows(self) -> usize {
        let autoplay = if self.autoplay > 0 || self.chips > 0 || self.autoplay_off {
            1 + self.chip_rows() + self.autoplay
        } else {
            0
        };
        self.queued + autoplay
    }

    fn row(self, row: usize) -> UpNextRow {
        match row.checked_sub(self.queued) {
            None => UpNextRow::Queued(row),
            Some(0) => UpNextRow::AutoplayLabel,
            Some(1) if self.chips > 0 => UpNextRow::AutoplayChips,
            Some(after) => UpNextRow::Autoplay(after - 1 - self.chip_rows()),
        }
    }

    pub(in crate::app) fn stops(self) -> usize {
        self.queued * 2 + self.chips + self.autoplay
    }

    /// The row that holds a keyboard stop.
    pub(in crate::app) fn stop_row(self, stop: usize) -> usize {
        let Some(after) = stop.checked_sub(self.queued * 2) else {
            return stop / 2;
        };
        if after < self.chips {
            return self.queued + 1;
        }
        self.queued + 1 + self.chip_rows() + (after - self.chips)
    }

    fn chip_stop(self, chip: usize) -> usize {
        self.queued * 2 + chip
    }

    fn autoplay_stop(self, index: usize) -> usize {
        self.queued * 2 + self.chips + index
    }

    /// Where a stop is once the first `taken` autoplay songs have left, the last of
    /// them for the end of the queue.
    fn stop_after_autoplay(self, stop: usize, taken: usize) -> Option<usize> {
        let first_song = self.autoplay_stop(0);
        match stop.checked_sub(first_song) {
            None if stop < self.queued * 2 => Some(stop),
            None => Some(stop + 2),
            Some(song) if song + 1 < taken => None,
            Some(song) if song + 1 == taken => Some(self.queued * 2),
            Some(_) => Some(stop + 2 - taken),
        }
    }
}

/// Wrapped queue headers and errors can change height as the window resizes.
fn measure_height(measured: Rc<Cell<Pixels>>) -> impl IntoElement {
    canvas(
        move |rect, window, _| {
            if measured.replace(rect.size.height) != rect.size.height {
                window.on_next_frame(|window, _| window.refresh());
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}

/// music.youtube.com enlarges Up next's row text at its large breakpoint.
fn up_next_text(window: &Window) -> f32 {
    if window.viewport_size().width >= px(1364.) {
        16.
    } else {
        14.
    }
}

impl Music {
    pub(in crate::app) fn up_next_layout(&self) -> UpNextLayout {
        UpNextLayout {
            queued: self.library.queue.tracks.len(),
            chips: self.autoplay_chips.len(),
            autoplay: self.autoplay_tracks.len(),
            autoplay_off: !self.library.autoplay
                && self.library.queue.chips.is_empty()
                && self
                    .library
                    .queue
                    .current()
                    .is_some_and(|track| track.details.episode.is_none()),
        }
    }

    /// Keeps the keyboard on its control when an autoplay song has joined the queue.
    pub(in crate::app) fn follow_autoplay_focus(&mut self, before: UpNextLayout) {
        let taken = before.autoplay - self.autoplay_tracks.len();
        if taken > 0 {
            self.queue_focus
                .rekey(|stop| before.stop_after_autoplay(stop, taken));
        }
    }

    fn queue_thumbnail_edge(&self) -> f32 {
        if self.mobile_layout { 48. } else { 32. }
    }

    fn up_next_row_height(&self) -> f32 {
        if self.mobile_layout {
            PHONE_ROW_HEIGHT
        } else {
            ROW_HEIGHT
        }
    }

    pub(super) fn min_queue_height(&self) -> f32 {
        let retry = if self.visible_queue_error().is_some() {
            RETRY_HEIGHT
        } else {
            0.
        };
        COMPACT_HEADER + self.up_next_row_height() + retry
    }

    pub(super) fn queue_header_above(&self, height: f32) -> QueueHeader {
        // Leave a full row even if Autoplay wraps and a page of songs failed to load.
        let error = if self.visible_queue_error().is_some() {
            ERROR_LINES as f32 * ERROR_LINE_HEIGHT + ERROR_PADDING * 2.
        } else {
            0.
        };
        if height < DEFAULT_HEADER + AUTOPLAY_LINE + self.up_next_row_height() + error {
            QueueHeader::Compact
        } else {
            QueueHeader::Full
        }
    }

    pub(in crate::app) fn up_next(
        &mut self,
        placement: QueueHeader,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let clip = self.player_slide.is_some_and(|slide| slide.can_clip)
            && !self.player_page.stacked
            && !window.is_a11y_active()
            && self.queue_focus.focused(window).is_none();
        let rows = self.up_next_layout().rows();
        self.scroll_areas.page = Some(Scroller::from(&self.player_page.queue_scroll));
        // Playing from, Save and Autoplay scroll with the rows on the web, so the
        // list reserves their height, measured on the last frame, as top padding.
        // The header hangs above row zero. If its padding fills the list, GPUI
        // draws no rows at the top and the header itself becomes unreachable.
        let header = match placement {
            QueueHeader::Beside => px(0.),
            QueueHeader::Compact => px(COMPACT_HEADER),
            QueueHeader::Full => self.player_page.queue_header.get(),
        };
        self.player_page.queue_header.set(header);
        let gutter = if scrolling::scrollbars_always_shown() {
            px(SCROLLBAR_GUTTER)
        } else {
            px(0.)
        };
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(
                        // The rows' area before scrolling, below the header and beside the
                        // gutter, less what the stacked page has scrolled out of view.
                        canvas(
                            cx.processor(|view, rect: Bounds<Pixels>, window, _| {
                                view.player_page
                                    .queue_bounds
                                    .set(rect.intersect(&window.content_mask().bounds));
                                view.follow_current_row(rect.size.height, window);
                            }),
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top(header)
                        .left_0()
                        .right(gutter)
                        .bottom_0(),
                    )
                    .child(
                        uniform_list(
                            // A held click belongs to the rows that were under the pointer at press.
                            ("up-next", self.library.queue.arrangement),
                            rows,
                            cx.processor(move |view, range: std::ops::Range<usize>, window, cx| {
                                view.retarget_queue_row();
                                let text = up_next_text(window);
                                let layout = view.up_next_layout();
                                // GPUI also requests row zero alone to measure the list.
                                if range.len() > 1 {
                                    let edge = view.queue_thumbnail_edge();
                                    pages::items::preload_rows(
                                        &mut view.artwork,
                                        range.clone(),
                                        edge,
                                        |row| match layout.row(row) {
                                            UpNextRow::Queued(i) => {
                                                view.library.queue.tracks.get(i).map(AsRef::as_ref)
                                            }
                                            UpNextRow::Autoplay(i) => view.autoplay_tracks.get(i),
                                            _ => None,
                                        },
                                    );
                                }
                                view.queue_focus
                                    .retain(range.clone(), window, |stop| layout.stop_row(stop));
                                // The list extends below the visible part of a slide.
                                // Always keep row zero when GPUI requests it for measurement.
                                let mut range = range;
                                if clip {
                                    let bottom = window.content_mask().bounds.bottom();
                                    while range.len() > 1
                                        && view.queue_row_origin(range.end - 1).y > bottom
                                    {
                                        range.end -= 1;
                                    }
                                }
                                range
                                    .map(|row| {
                                        if row == 0 {
                                            view.first_queue_row(placement, text, cx)
                                        } else {
                                            view.up_next_list_row(row, text, cx)
                                        }
                                    })
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.player_page.queue_scroll)
                        .pt(header)
                        .pr(gutter)
                        .size_full(),
                    ),
            )
            .when_some(self.visible_queue_error(), |panel, error| {
                panel.child(self.queue_retry_row(error, placement != QueueHeader::Full, cx))
            })
            .into_any_element()
    }

    fn queue_retry_row(&self, error: &str, compact: bool, cx: &mut Context<Self>) -> Div {
        let theme = self.theme;
        let summary = SharedString::from(pages::error_summary(error));
        let label = if compact {
            "Retry loading the queue"
        } else {
            "Retry"
        };
        let message = StyledText::new(if compact {
            label.into()
        } else {
            summary.clone()
        });
        let row = div().flex_shrink_0();
        #[cfg(all(test, unix))]
        let row = native_tests::layout::observe_queue_error(row, &message);
        let retry = div()
            .id("retry-queue")
            .role(Role::Button)
            .hint(summary.clone(), theme)
            .aria_label(label)
            .aria_description(summary)
            .keyboard_control(theme)
            .flex_shrink_0()
            .text_size(px(14.))
            .text_color(theme.text)
            .cursor_pointer()
            .hover(|button| button.bg(gpui::white().opacity(0.1)))
            .on_click(cx.listener(|view, _, _, cx| view.retry_queue(cx)));
        if compact {
            return row.child(
                retry
                    .w_full()
                    .line_height(px(RETRY_HEIGHT))
                    .text_center()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0x3ea6ff))
                    .child(message),
            );
        }

        row.flex()
            .items_center()
            .px(px(8.))
            .py(px(ERROR_PADDING))
            .gap(px(12.))
            .text_size(px(14.))
            .text_color(theme.muted)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .line_height(px(ERROR_LINE_HEIGHT))
                    .line_clamp(ERROR_LINES)
                    .text_ellipsis()
                    .child(message),
            )
            .child(retry.px(px(12.)).py(px(8.)).child(label))
    }

    /// GPUI asks for row zero twice to measure the list, even far down the queue.
    /// Its height is fixed, so only build its controls when it comes into view.
    fn first_queue_row(&self, placement: QueueHeader, text: f32, cx: &Context<Self>) -> AnyElement {
        canvas(
            cx.processor(move |view, bounds: Bounds<Pixels>, window, cx| {
                let mut row = view.up_next_list_row(0, text, cx);
                if placement != QueueHeader::Beside {
                    // The header hangs in the list's top padding. This keeps it before
                    // the first row in Tab order and lets it scroll away with the row.
                    let header = view.up_next_header(placement == QueueHeader::Compact, cx);
                    row = div()
                        .relative()
                        .child(
                            div()
                                .absolute()
                                .bottom_full()
                                .left_0()
                                .right_0()
                                .child(header),
                        )
                        .child(row)
                        .into_any_element();
                }
                row.prepaint_as_root(
                    bounds.origin,
                    bounds.size.map(AvailableSpace::Definite),
                    window,
                    cx,
                );
                row
            }),
            |_, mut row, window, cx| row.paint(window, cx),
        )
        .w_full()
        .h(px(self.up_next_row_height()))
        .into_any_element()
    }

    fn up_next_list_row(&mut self, row: usize, text: f32, cx: &mut Context<Self>) -> AnyElement {
        let layout = self.up_next_layout();
        let height = self.up_next_row_height();
        match layout.row(row) {
            UpNextRow::Queued(row) => self.queue_row(row, text, cx),
            // The web spaces the label and filters further apart than a row; these two
            // rows place them as it does, with the filters 54 px and the label's line below
            // the label row's top. That leaves them 9 px shorter overall, or 7 px taller
            // below 616 px.
            UpNextRow::AutoplayLabel => div()
                .w_full()
                .h(px(height))
                .px(px(12.))
                .pt(px(24.))
                .text_size(px(text))
                .line_height(relative(1.2))
                .font_weight(FontWeight::MEDIUM)
                .text_color(gpui::white().opacity(0.5))
                .child(if layout.autoplay_off {
                    "Autoplay is off"
                } else {
                    "Autoplay is on"
                })
                .into_any_element(),
            UpNextRow::AutoplayChips => {
                let stops = (0..self.autoplay_chips.len())
                    .map(|chip| self.queue_focus.handle(layout.chip_stop(chip), cx))
                    .collect();
                div()
                    .w_full()
                    .h(px(height))
                    .pt(px((54. + text * 1.2).round() - height))
                    .child(
                        self.queue_chips(ChipSection::Autoplay, cx)
                            .focus_handles(stops),
                    )
                    .into_any_element()
            }
            UpNextRow::Autoplay(index) => self.autoplay_row(index, text, cx),
        }
    }

    pub(super) fn up_next_header(&mut self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let save_bounds = HintAnchor::default();
        let measured = save_bounds.clone();
        let focus = self
            .player_page
            .queue_header_focus
            .get_or_insert_with(|| cx.focus_handle());
        div()
            .track_focus(focus)
            .relative()
            .flex()
            .flex_col()
            .when(!compact, |header| {
                header.child(measure_height(self.player_page.queue_header.clone()))
            })
            .child(
                div()
                    .when(compact, |source| source.h(px(COMPACT_SOURCE)))
                    .when(!compact, |source| source.py(px(16.)))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .child(div().flex_1().min_w_0().flex().flex_col().when_some(
                        self.library.queue.playing_from.clone(),
                        |header, source| {
                            header
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .line_height(px(18.))
                                        .text_color(gpui::white().opacity(0.7))
                                        .child(text!("Playing from")),
                                )
                                .child(
                                    full_text(div().id("queue-source"), source.clone(), theme)
                                        .one_line()
                                        .text_size(px(14.))
                                        .line_height(px(20.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(ClampedText::single_line(left_to_right(source))),
                                )
                        },
                    ))
                    .child(
                        div()
                            .id("save-queue")
                            .role(Role::Button)
                            .aria_label("Save")
                            .keyboard_control(theme)
                            .h(px(32.))
                            .w(px(90.))
                            .pl(px(12.))
                            .pr(px(8.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .rounded_full()
                            .bg(theme.text)
                            .text_color(rgb(0x030303))
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .cursor_pointer()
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
                            .child(icon("save-playlist", 24., rgb(0x030303).into()))
                            .child("Save")
                            .on_click(cx.listener(move |view, _, window, cx| {
                                if view.account.is_none() {
                                    view.open_sign_in_prompt(
                                        SignInPrompt::SaveToPlaylist,
                                        window,
                                        cx,
                                    );
                                    if let Some(overlay) = &mut view.overlay {
                                        overlay.placement =
                                            Some(OverlayPlacement::Button(save_bounds.get()));
                                    }
                                    return;
                                }
                                view.playlist_picker_for_snapshot(
                                    view.library.queue.tracks.clone(),
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
            // A mix plays on without autoplay, so the web shows its filters instead.
            .map(|header| {
                if self.library.queue.chips.is_empty() {
                    header.child(self.autoplay_switch(compact, cx))
                } else {
                    header.child(
                        div()
                            .py(px(if compact {
                                (COMPACT_FILTERS - 32.) / 2.
                            } else {
                                18.
                            }))
                            .child(self.queue_chips(ChipSection::Queue, cx)),
                    )
                }
            })
            .into_any_element()
    }

    /// A mix's filters, as the web's 32 px chips.
    fn queue_chips(&self, section: ChipSection, cx: &mut Context<Self>) -> ChipRow {
        let (id, chips) = match section {
            ChipSection::Queue => ("queue-chip", &self.library.queue.chips),
            ChipSection::Autoplay => ("autoplay-chip", &self.autoplay_chips),
        };
        chip_row(id).labeled(chips.iter().enumerate().map(|(index, chip)| {
            let label = SharedString::from(chip.label.clone());
            let chip = filter_chip((id, index), label.clone(), chip.selected, self.theme)
                .aria_toggled(chip.selected.into())
                .h(px(32.))
                .when(!chip.selected, |chip| chip.bg(gpui::white().opacity(0.1)))
                .on_click(
                    cx.listener(move |view, _, _, cx| view.select_queue_chip(section, index, cx)),
                );
            (label, chip)
        }))
    }

    fn autoplay_switch(&self, compact: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let on = self.library.autoplay;
        let blue = rgb(0x3ea6ff);
        div()
            .id("autoplay-toggle")
            .role(Role::Switch)
            .aria_label("Autoplay")
            .aria_description("Add similar content to the end of the queue")
            .aria_toggled(on.into())
            .keyboard_control(self.theme)
            .border_0()
            .when(compact, |toggle| toggle.h(px(COMPACT_FILTERS)))
            .when(!compact, |toggle| toggle.min_h(px(50.)).mb(px(12.)))
            .flex_shrink_0()
            .py(px(4.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(4.))
            .cursor_pointer()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(14.))
                            .line_height(px(20.))
                            .font_weight(FontWeight::MEDIUM)
                            .child("Autoplay"),
                    )
                    .when(!compact, |label| {
                        label.child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(AUTOPLAY_LINE))
                                .text_color(rgb(SECONDARY))
                                .child("Add similar content to the end of the queue"),
                        )
                    }),
            )
            .child(
                div()
                    .w(px(36.))
                    .h(px(14.))
                    .mr(px(11.))
                    .relative()
                    .rounded_full()
                    .bg(if on {
                        Hsla::from(blue).opacity(0.5)
                    } else {
                        gpui::white().opacity(0.3)
                    })
                    .child(
                        div()
                            .absolute()
                            .top(px(-3.))
                            .left(px(if on { 16. } else { 0. }))
                            .size(px(20.))
                            .rounded_full()
                            .bg(if on { blue } else { rgb(0x909090) }),
                    ),
            )
            .on_click(cx.listener(|view, _, _, cx| view.toggle_autoplay(cx)))
    }

    pub(in crate::app) fn autoplay_notice(
        &self,
        player_height: f32,
        width: f32,
        cx: &Context<Self>,
    ) -> Div {
        div()
            .absolute()
            .inset_0()
            .on_children_prepainted(self.covers_video())
            .child(
                div()
                    .id("autoplay-notice")
                    .absolute()
                    .left(px(16.))
                    .bottom(px(player_height + 16.))
                    .w(px(370.))
                    .max_w(px((width - 32.).max(0.)))
                    .p(px(24.))
                    .border_1()
                    .border_color(gpui::white().opacity(0.1))
                    .rounded(px(2.))
                    .bg(self.theme.panel)
                    .occlude()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(24.))
                            .line_height(px(32.))
                            .font_weight(FontWeight::BOLD)
                            .child(text!("Autoplay is now off")),
                    )
                    .child(
                        div()
                            .mt(px(8.))
                            .text_size(px(14.))
                            .line_height(px(20.))
                            .text_color(rgb(SECONDARY))
                            .child(
                                "This setting controls autoplay for tracks, albums, and playlists",
                            ),
                    )
                    .child(
                        div()
                            .id("dismiss-autoplay-notice")
                            .role(Role::Button)
                            .aria_label("Got it")
                            .keyboard_control(self.theme)
                            .mt(px(24.))
                            .self_end()
                            .h(px(36.))
                            .px(px(16.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xf1f1f1))
                            .cursor_pointer()
                            .hover(|button| button.bg(gpui::white().opacity(0.1)))
                            .child("Got it")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.autoplay_notice_open = false;
                                cx.notify();
                            })),
                    ),
            )
    }

    fn queue_row(&mut self, row: usize, text: f32, cx: &mut Context<Self>) -> AnyElement {
        let reorder = self.player_page.reorder;
        let index = reorder.map_or(row, |reorder| reorder.source(row));
        // A press only drags once it moves; until then it is a click.
        let dragged =
            self.player_page.press.is_none() && reorder.is_some_and(|reorder| reorder.to == row);
        // As on the web, the dragged row leaves an empty slot where it will land while a
        // copy of it follows the pointer.
        if dragged {
            return div().h(px(self.up_next_row_height())).into_any_element();
        }
        let Some(track) = self.library.queue.tracks.get(index).cloned() else {
            return div().h(px(self.up_next_row_height())).into_any_element();
        };
        let active = self.library.queue.index == Some(index);
        let playing = active && self.transport().status == media_controls::PlaybackStatus::Playing;
        let row_focus = self.queue_focus.handle(row * 2, cx);
        let menu_focus = self.queue_focus.handle(row * 2 + 1, cx);
        let arrangement = self.library.queue.arrangement;
        let menu = self.row_menu(
            ("queue-menu", index),
            menu_focus,
            cx,
            move |view, window, cx| {
                // The release can arrive before the new rows are painted.
                if view.library.queue.arrangement != arrangement {
                    return;
                }
                view.cancel_queue_drag();
                view.open_queue_menu(index, window, cx);
            },
        );
        self.track_row(
            ("queue-row", index),
            &track,
            text,
            active.then_some(playing),
            Some(menu),
            row_focus,
            move |view, cx| view.play_queue_row(index, cx),
            cx,
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |view, event: &MouseDownEvent, _, _| {
                view.player_page.reorder = Some(Reorder {
                    from: index,
                    to: index,
                });
                view.player_page.grab = event.position - view.queue_row_origin(row);
                view.player_page.drag_pointer = event.position;
                view.player_page.press = Some(event.position);
                view.drag = Some(Drag::Queue);
                view.press_song(&track.version(view.library.video).id);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                view.open_queue_menu(index, window, cx);
            }),
        )
        .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
            // A press that moved, or whose drag was cancelled, is no longer a click. The
            // second click of a double-click must not pause the song the first one played.
            if view.player_page.press.is_some() && event.click_count() == 1 {
                view.play_queue_row(index, cx);
            }
        }))
        .into_any_element()
    }

    /// Where queue row `row` sits in the window, as last drawn.
    fn queue_row_origin(&self, row: usize) -> Point<Pixels> {
        let bounds = self.player_page.queue_bounds.get();
        let scrolled = self
            .player_page
            .queue_scroll
            .0
            .borrow()
            .base_handle
            .offset()
            .y;
        point(
            bounds.left(),
            bounds.top() + scrolled + self.player_page.queue_row_height * row as f32,
        )
    }

    /// The copy of a dragged queue row that follows the pointer: the web's hovered row,
    /// with its play glyph and More button, on an opaque grey.
    fn floating_queue_row(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let reorder = self.player_page.reorder?;
        let track = self.library.queue.tracks.get(reorder.from)?.clone();
        let active = self.library.queue.index == Some(reorder.from);
        let playing = active && self.transport().status == media_controls::PlaybackStatus::Playing;
        let row_width = self.player_page.queue_bounds.get().size.width;
        let grab = self.player_page.grab;
        let natural = px(FLOAT_NATURAL_WIDTH);
        let shift = if grab.x < natural {
            grab.x
        } else {
            natural * (grab.x / row_width)
        };
        let width = row_width + px(FLOAT_EXTRA_WIDTH);
        let origin = self.player_page.drag_pointer - grab - point(shift, px(0.));
        let more = div()
            .id("more")
            .flex()
            .items_center()
            .justify_center()
            .invisible()
            .group_hover("up-next-row", |more| more.visible())
            .child(icon("more", 24., self.theme.text));
        // A picture of the row, not a Tab stop: it takes a focus handle of its own.
        let row = self
            .track_row(
                ("queue-float", reorder.from),
                &track,
                up_next_text(window),
                active.then_some(playing),
                Some(more),
                cx.focus_handle(),
                |_, _| {},
                cx,
            )
            .w(width)
            .relative()
            .bg(rgb(FLOAT_BG))
            .cursor_move()
            .child(Self::video_cover_slot_canvas(
                VideoCoverSlot::DraggedRow,
                cx.weak_entity(),
            ));
        Some(deferred(anchored().position(origin).snap_to_window().child(row)).into_any_element())
    }

    pub(super) fn play_queue_row(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.library.queue.index == Some(index) {
            self.toggle_play(cx);
        } else if self.library.queue.select(index) {
            self.listening.restored = None;
            self.play_current(cx);
        }
    }

    pub(in crate::app) fn open_queue_menu(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(track) = self.library.queue.track(index).cloned() else {
            return;
        };
        self.open_track_menu(track, None, window, cx);
        if let Some(overlay) = &mut self.overlay
            && let Overlay::Track { queue_entry, .. } = &mut overlay.kind
        {
            *queue_entry = Some(dialogs::QueueMenuEntry::Queued {
                index,
                arrangement: self.library.queue.arrangement,
                player: false,
            });
        }
    }

    /// The playing song's menu in the player bar or on the player page.
    pub(in crate::app) fn open_player_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(playing) = self.library.queue.index else {
            return;
        };
        self.open_queue_menu(playing, window, cx);
        if let Some(overlay) = &mut self.overlay
            && let Overlay::Track {
                queue_entry: Some(dialogs::QueueMenuEntry::Queued { player, .. }),
                ..
            } = &mut overlay.kind
        {
            *player = true;
        }
    }

    pub(super) fn open_autoplay_menu(
        &mut self,
        track: Track,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_track_menu(track, None, window, cx);
        if let Some(overlay) = &mut self.overlay
            && let Overlay::Track { queue_entry, .. } = &mut overlay.kind
        {
            *queue_entry = Some(dialogs::QueueMenuEntry::Autoplay);
        }
    }

    fn autoplay_row(&mut self, index: usize, text: f32, cx: &mut Context<Self>) -> AnyElement {
        let Some(track) = self.autoplay_tracks.get(index).cloned() else {
            return div().h(px(self.up_next_row_height())).into_any_element();
        };
        let stop = self.up_next_layout().autoplay_stop(index);
        let row_focus = self.queue_focus.handle(stop, cx);
        let context_track = track.clone();
        let pressed = track.id.clone();
        let bounds = Rc::new(Cell::new(Bounds::default()));
        let measured = bounds.clone();
        // The web keeps an autoplay song's duration on hover, with no menu button;
        // a right-click still opens its menu, and so do the keys that stand in for one.
        self.track_row(
            ("autoplay-row", index),
            &track,
            text,
            None,
            None,
            row_focus,
            move |view, cx| view.play_recommendation(index, cx),
            cx,
        )
        // The pointer rests on these rows to read them too, so only a press looks up the song.
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |view, _, _, _| view.press_song(&pressed)),
        )
        .child(
            canvas(move |rect, _, _| measured.set(rect), |_, _, _, _| {})
                .absolute()
                .inset_0(),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                view.open_autoplay_menu(context_track.clone(), window, cx);
            }),
        )
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
            let keystroke = &event.keystroke;
            let menu_key = match keystroke.key.as_str() {
                "menu" => !keystroke.modifiers.modified(),
                "f10" => keystroke.modifiers == Modifiers::shift(),
                _ => false,
            };
            if !menu_key {
                return;
            }
            cx.stop_propagation();
            view.open_autoplay_menu(track.clone(), window, cx);
            if let Some(overlay) = &mut view.overlay {
                // Under the row, as a menu button's menu opens under the button.
                overlay.placement = Some(OverlayPlacement::Button(bounds.get()));
            }
        }))
        .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
            // The first click of a double-click has already moved the rows.
            if event.click_count() == 1 {
                view.play_recommendation(index, cx);
            }
        }))
        .into_any_element()
    }

    /// The shared row: thumbnail with its play state, title, artist and duration. As on
    /// the web, the Tab stop is the play button over the thumbnail, which `play` presses
    /// from the keyboard and which takes the focus ring and shows its icon.
    #[expect(
        clippy::too_many_arguments,
        reason = "Up next rows take their position, text size, playing state and menu from different callers"
    )]
    fn track_row(
        &mut self,
        id: (&'static str, usize),
        track: &Track,
        text: f32,
        // `Some(playing)` for the current track.
        current: Option<bool>,
        menu: Option<Stateful<Div>>,
        focus: FocusHandle,
        play: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let inset = px(8.);
        let active = current.is_some();
        let playing = current == Some(true);
        let phone = self.mobile_layout;
        let art = self.row_thumbnail(
            track.thumbnail.as_deref(),
            self.queue_thumbnail_edge(),
            ArtworkShape::Rounded(2.),
            track.details.wide_thumbnail,
            None,
            false,
        );
        let overlay = |name: &'static str| {
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(pages::items::THUMBNAIL_SCRIM_RADIUS))
                .bg(rgba(pages::items::THUMBNAIL_SCRIM))
                .child(icon(name, 24., gpui::white()))
        };
        let theme = self.theme;
        // As on the web, the playing song keeps its speaker until the pointer is on its art.
        let reveal = if playing {
            "up-next-art"
        } else {
            "up-next-row"
        };
        // Transparent rather than invisible, so it stays a Tab stop until hovered.
        let play = Rc::new(play);
        let assisted = play.clone();
        let play_label: SharedString = if playing {
            "Pause".into()
        } else {
            format!("Play {}", track.title).into()
        };
        let play_button = |name: &'static str| {
            overlay(name)
                .id("play-button")
                .role(Role::Button)
                .aria_label(play_label)
                .track_focus(&focus)
                .opacity(0.)
                .group_hover(reveal, |overlay| overlay.opacity(1.))
                .keyboard_focus_style(theme, |overlay| overlay.opacity(1.))
                .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                    // The row takes pointer clicks, so a drag can still start from here.
                    if matches!(event, ClickEvent::Keyboard(_)) {
                        play(view, cx);
                    }
                }))
                .on_a11y_action(
                    AccessibleAction::Click,
                    assistive_press(cx, move |view, _, cx| assisted(view, cx)),
                )
        };
        let title = SharedString::from(track.title.clone());
        let duration = track
            .duration
            .map(|seconds| clock(seconds as f64))
            .unwrap_or_default();
        div()
            .id(id)
            .role(Role::ListItem)
            .aria_label(pages::items::spoken_track_name(track))
            .group("up-next-row")
            .relative()
            .w_full()
            .h(px(self.up_next_row_height()))
            .px(inset)
            .flex()
            .items_center()
            .text_size(px(text))
            .line_height(px(text * 1.2))
            .cursor_pointer()
            .when(active, |row| row.bg(gpui::white().opacity(0.1)))
            .when(!phone, |row| {
                row.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .h(px(1.))
                        .bg(gpui::white().opacity(0.1)),
                )
            })
            .child(
                art.group("up-next-art")
                    .when(active, |thumb| {
                        thumb.child(
                            overlay(if playing { "volume" } else { "play" })
                                .group_hover(reveal, |overlay| overlay.invisible()),
                        )
                    })
                    .child(play_button(if playing { "pause" } else { "play" })),
            )
            .child(
                div()
                    .ml(px(16.))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(full_text(
                        div()
                            .id("title")
                            .one_line()
                            .font_weight(FontWeight::MEDIUM)
                            .child(ClampedText::single_line(left_to_right(title.clone()))),
                        title,
                        self.theme,
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .when(track.details.live, |line| {
                                line.child(pages::items::live_badge())
                            })
                            .child(
                                self.byline(
                                    track.details.explicit,
                                    vec![CreditRun::Plain(track.artist.clone())],
                                    text,
                                    cx,
                                )
                                .flex_1()
                                .text_color(rgb(SECONDARY)),
                            ),
                    ),
            )
            .child(
                div()
                    .ml(px(16.))
                    .w(px(35.))
                    .h(px(36.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_end()
                    .text_color(rgb(SECONDARY))
                    .when(menu.is_some(), |duration| {
                        duration.group_hover("up-next-row", |duration| duration.invisible())
                    })
                    .child(duration),
            )
            .children(menu.map(|menu| menu.absolute().right(inset).size(px(36.))))
    }

    /// The hover menu button that replaces the duration, as on the web. Keyboard focus
    /// reveals it too, over the duration it would cover.
    fn row_menu(
        &self,
        id: (&'static str, usize),
        focus: FocusHandle,
        cx: &mut Context<Self>,
        open: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let theme = self.theme;
        self.menu_button(id, cx, open)
            .track_focus(&focus)
            .opacity(0.)
            .group_hover("up-next-row", |menu| menu.opacity(1.))
            .menu_focus_style(theme, self.quiet_menu_button, move |menu| {
                menu.opacity(1.).bg(theme.raised)
            })
    }

    /// Follow the pointer while reordering, scrolling the list when it nears either edge.
    pub(in crate::app) fn drag_queue_row(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(previous) = self.player_page.reorder else {
            return;
        };
        let starting = self.player_page.press.is_some();
        if let Some(press) = self.player_page.press {
            let moved = position - press;
            // The web starts dragging a row once the pointer has moved more than 2px.
            if f32::from(moved.x).hypot(f32::from(moved.y)) <= 2. {
                return;
            }
            self.player_page.press = None;
        }
        self.player_page.drag_pointer = position;
        self.retarget_queue_row();
        if starting || self.player_page.reorder != Some(previous) {
            self.content_view.update(cx, |_, cx| cx.notify());
        } else {
            self.dragged_row.update(cx, |_, cx| cx.notify());
        }
        if self.queue_edge_speed() != 0. && !self.player_page.autoscrolling {
            self.player_page.autoscrolling = true;
            cx.spawn(async move |view, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(16))
                        .await;
                    let scrolling = view
                        .update(cx, |view, cx| view.autoscroll_queue(cx))
                        .unwrap_or(false);
                    if !scrolling {
                        break;
                    }
                }
            })
            .detach();
        }
    }

    /// Pixels per frame to scroll Up next: negative near the top edge, positive near the bottom.
    fn queue_edge_speed(&self) -> f32 {
        const EDGE: f32 = 48.;
        const FASTEST: f32 = 12.;
        let bounds = self.player_page.queue_bounds.get();
        // `bounds` starts below the header, which scrolls away with the rows, so once
        // the list scrolls, rows show above it and the edge moves up with them.
        let scrolled = -self
            .player_page
            .queue_scroll
            .0
            .borrow()
            .base_handle
            .offset()
            .y;
        let top = bounds.top() - scrolled.clamp(px(0.), self.player_page.queue_header.get());
        let y = self.player_page.drag_pointer.y;
        let above = f32::from(y - top);
        let below = f32::from(bounds.bottom() - y);
        if above < EDGE {
            -FASTEST * (1. - above.max(0.) / EDGE)
        } else if below < EDGE {
            FASTEST * (1. - below.max(0.) / EDGE)
        } else {
            0.
        }
    }

    /// When another song starts, music.youtube.com centers its row if the row is out
    /// of view and leaves the list alone otherwise, even after the list was scrolled away.
    fn follow_current_row(&mut self, below_header: Pixels, window: &Window) {
        // GPUI snaps each row to device pixels. Even a fraction of a pixel
        // per row can put a drag target many songs away in a long queue.
        let row = window.pixel_snap(px(self.up_next_row_height()));
        let old_row = std::mem::replace(&mut self.player_page.queue_row_height, row);
        let queue = &self.library.queue;
        let (Some(index), Some(current)) = (queue.index, queue.current()) else {
            return;
        };
        let previous = self
            .player_page
            .followed
            .replace((index, current.id.clone()));
        let scroll = self.player_page.queue_scroll.0.borrow();
        // Opening the page or moving keyboard focus takes priority.
        if scroll.deferred_scroll_to_item.is_some() {
            return;
        }
        // Moving a row above this song can change its index without starting a
        // new song. A different copy of the same song still counts as a change.
        let same_song = previous.is_some_and(|(old_index, id)| {
            id == current.id
                && (old_index == index
                    || queue
                        .tracks
                        .get(old_index)
                        .is_none_or(|track| track.id != id))
        });
        let offset = scroll.base_handle.offset();
        let mut top = -offset.y;
        // Preserve the first visible row when the layout or display scale changes.
        if old_row > px(0.) && old_row != row {
            top = row * (top / old_row);
        }
        let header = self.player_page.queue_header.get();
        let row_top = row * index as f32;
        let bottom = row * (index + 1) as f32;
        if same_song {
            // Only correct clipping caused by the resize itself, even when the
            // player passes through the stacked layout on its way to a wide one.
            if self.player_page.reorder.is_none()
                && bottom > top + below_header
                && scroll.last_item_size.is_some_and(|old| {
                    let previous_bottom = old_row * (index + 1) as f32 + offset.y;
                    window.pixel_snap(previous_bottom - old.item.height) <= px(0.)
                })
            {
                top = bottom - below_header;
            }
        } else if !self.player_page.stacked
            && (row_top < top - header || bottom > top + below_header)
        {
            let end = (row * self.up_next_layout().rows() as f32 - below_header).max(px(0.));
            let centered = row_top + (row + header - below_header) / 2.;
            top = centered.clamp(px(0.), end);
        }
        if top != -offset.y {
            scroll.base_handle.set_offset(point(offset.x, -top));
        }
    }

    fn autoscroll_queue(&mut self, cx: &mut Context<Self>) -> bool {
        let speed = self.queue_edge_speed();
        if self.player_page.reorder.is_none() || speed == 0. {
            self.player_page.autoscrolling = false;
            return false;
        }
        {
            let state = self.player_page.queue_scroll.0.borrow();
            let handle = &state.base_handle;
            let offset = handle.offset();
            let bottom = -handle.max_offset().y;
            let y = (offset.y - px(speed)).clamp(bottom.min(px(0.)), px(0.));
            if y == offset.y {
                drop(state);
                self.player_page.autoscrolling = false;
                return false;
            }
            handle.set_offset(point(offset.x, y));
        }
        self.content_view.update(cx, |_, cx| cx.notify());
        true
    }

    fn retarget_queue_row(&mut self) {
        let Some(reorder) = &mut self.player_page.reorder else {
            return;
        };
        if self.player_page.press.is_some() {
            return;
        }
        let position = self.player_page.drag_pointer;
        let bounds = self.player_page.queue_bounds.get();
        let scroll = self.player_page.queue_scroll.0.borrow();
        let handle = &scroll.base_handle;
        let scrolled = handle.offset().y.clamp(-handle.max_offset().y, px(0.));
        let row = (position.y - bounds.top() - scrolled) / self.player_page.queue_row_height;
        let last = self.library.queue.tracks.len().saturating_sub(1);
        reorder.to = (row.max(0.) as usize).min(last);
    }

    pub(in crate::app) fn drop_queue_row(&mut self, cx: &mut Context<Self>) {
        self.retarget_queue_row();
        let Some(Reorder { from, to }) = self.player_page.reorder.take() else {
            return;
        };
        // A press that never became a drag was the row's click.
        if self.player_page.press.take().is_some() {
            return;
        }
        if self.library.queue.move_track(from, to) {
            self.queue_changed(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Reorder, UpNextLayout, UpNextRow};
    use crate::{catalog::Track, library::Queue};

    #[test]
    fn keyboard_stops_reach_autoplay_filters_between_the_queue_and_its_songs() {
        let layout = UpNextLayout {
            queued: 2,
            chips: 3,
            autoplay: 2,
            autoplay_off: false,
        };
        assert_eq!(layout.rows(), 2 + 1 + 1 + 2);
        assert!(matches!(layout.row(3), UpNextRow::AutoplayChips));
        assert!(matches!(layout.row(4), UpNextRow::Autoplay(0)));
        assert_eq!(layout.stops(), 2 * 2 + 3 + 2);
        // Each queued row and menu, the three filters, then each autoplay row.
        let rows: Vec<_> = (0..layout.stops())
            .map(|stop| layout.stop_row(stop))
            .collect();
        assert_eq!(rows, [0, 0, 1, 1, 3, 3, 3, 4, 5]);
        assert_eq!(layout.chip_stop(0), 4);
        assert_eq!(layout.autoplay_stop(1), 8);
    }

    #[test]
    fn dragged_rows_preview_exactly_the_order_they_drop_into() {
        let ids = ["a", "b", "c", "d", "e"];
        for from in 0..ids.len() {
            for to in 0..ids.len() {
                let mut queue = Queue {
                    tracks: ids
                        .iter()
                        .map(|id| Track {
                            id: (*id).into(),
                            title: String::new(),
                            artist: String::new(),
                            album: None,
                            duration: None,
                            thumbnail: None,
                            details: Default::default(),
                        })
                        .map(std::sync::Arc::new)
                        .collect::<Vec<_>>()
                        .into(),
                    ..Default::default()
                };
                queue.move_track(from, to);
                let dropped = queue.tracks.iter().map(|track| track.id.as_str());
                let preview = (0..ids.len()).map(|row| ids[Reorder { from, to }.source(row)]);
                assert!(preview.eq(dropped), "moving {from} to {to}");
            }
        }
    }
}
