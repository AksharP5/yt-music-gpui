use crate::{
    app::{KeyboardControl, keep_menu_focus},
    catalog::{BrowseChoice, BrowseLink},
    theme::Theme,
};
use gpui::{prelude::*, *};

pub enum CountryPickerEvent {
    Choose(BrowseLink),
}

/// The web's chart country dropdown, measured from music.youtube.com: 307px
/// wide, a "Select a country" heading, then 48px rows with a check on the
/// current country and a divider after the pinned ones. Like the web, it opens
/// with no country highlighted: Tab or an arrow moves focus onto a row, Up and
/// Down move it along, and Enter chooses. Escape closes it through the app's
/// overlays.
pub struct CountryPicker {
    choices: Vec<BrowseChoice>,
    /// How many countries sit above the divider.
    divider: Option<usize>,
    rows: Vec<FocusHandle>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    theme: Theme,
}

pub const PICKER_WIDTH: f32 = 307.;
const HEADING: f32 = 64.;
const ROW: f32 = 48.;
/// The web's list, padding included, before it scrolls.
const LIST_HEIGHT: f32 = 438.;

impl EventEmitter<CountryPickerEvent> for CountryPicker {}

impl CountryPicker {
    pub const MARGIN: f32 = 8.;

    pub fn new(
        choices: Vec<BrowseChoice>,
        divider: Option<usize>,
        scroll: ScrollHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        if let Some(selected) = choices.iter().position(|choice| choice.selected) {
            scroll.scroll_to_item(selected);
        }
        Self {
            rows: choices
                .iter()
                .map(|_| cx.focus_handle().tab_stop(true))
                .collect(),
            choices,
            divider,
            focus: cx.focus_handle(),
            scroll,
            theme: Theme::load(),
        }
    }

    fn choose(&self, index: usize, cx: &mut Context<Self>) {
        if let Some(choice) = self.choices.get(index) {
            cx.emit(CountryPickerEvent::Choose(choice.target.clone()));
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() || self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() - 1;
        let focused = self.rows.iter().position(|row| row.is_focused(window));
        let target = match (event.keystroke.key.as_str(), focused) {
            ("down", Some(index)) => (index + 1).min(last),
            ("up", Some(index)) => index.saturating_sub(1),
            ("down" | "home", _) => 0,
            ("up" | "end", _) => last,
            _ => return,
        };
        let Some(row) = self.rows.get(target) else {
            return;
        };
        self.scroll.scroll_to_item(target);
        window.focus(row, cx);
        cx.stop_propagation();
        cx.notify();
    }
}

impl Focusable for CountryPicker {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for CountryPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Leave room for the heading and the two one-pixel borders.
        let available = window.viewport_size().height - px(2. * Self::MARGIN + HEADING + 2.);
        let height = available.clamp(px(0.), px(LIST_HEIGHT));
        keep_menu_focus(window, &self.scroll, height, || {
            self.rows.iter().position(|row| row.is_focused(window))
        });
        let theme = self.theme;
        let line = gpui::white().opacity(0.1);
        let menu: Hsla = rgb(0x212121).into();
        let highlight = gpui::white().opacity(0.05);
        let rows =
            self.choices
                .iter()
                .zip(&self.rows)
                .enumerate()
                .map(|(index, (choice, focus))| {
                    let row = div()
                        .id(("country", index))
                        .role(Role::ListBoxOption)
                        .aria_label(choice.label.clone())
                        .aria_selected(choice.selected)
                        .track_focus(focus)
                        .h(px(ROW))
                        .pl(px(7.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .hover(|row| row.bg(highlight))
                        // The web's 5% fill inside Chrome's ring, which the list clips at the sides.
                        .focus_ring(theme, menu, |row| row.bg(highlight))
                        .cursor_pointer()
                        .child(
                            div()
                                .size(px(40.))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(choice.selected, |column| {
                                    column.child(
                                        svg().path("check").size(px(24.)).text_color(theme.text),
                                    )
                                }),
                        )
                        .child(choice.label.clone())
                        .on_click(cx.listener(move |picker, _, _, cx| picker.choose(index, cx)));
                    div()
                        .child(row)
                        .when(self.divider == Some(index + 1), |slot| {
                            slot.child(div().mx(px(16.)).w(px(260.)).h(px(1.)).bg(line))
                        })
                });
        div()
            .id("country-picker")
            .track_focus(&self.focus)
            .key_context("CountryPicker")
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .w(px(PICKER_WIDTH))
            .rounded(px(2.))
            .border_1()
            .border_color(line)
            .bg(menu)
            .text_color(theme.text)
            .text_size(px(14.))
            .shadow_lg()
            .child(
                div()
                    .h(px(HEADING))
                    .pl(px(28.))
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(line)
                    .child("Select a country"),
            )
            .child(
                div()
                    .id("country-choices")
                    .role(Role::ListBox)
                    .aria_label("Select a country")
                    .max_h(height)
                    .py(px(8.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(rows),
            )
    }
}
