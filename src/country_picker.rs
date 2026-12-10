use crate::{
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
const ROW: f32 = 48.;
/// The web's list, padding included, before it scrolls.
const LIST_HEIGHT: f32 = 438.;

impl EventEmitter<CountryPickerEvent> for CountryPicker {}

impl CountryPicker {
    pub fn new(choices: Vec<BrowseChoice>, divider: Option<usize>, cx: &mut Context<Self>) -> Self {
        let scroll = ScrollHandle::new();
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let line = gpui::white().opacity(0.1);
        let menu: Hsla = rgb(0x212121).into();
        let highlight = gpui::white().opacity(0.05);
        let blue: Hsla = rgb(0x3ea6ff).into();
        let rows =
            self.choices
                .iter()
                .zip(&self.rows)
                .enumerate()
                .map(|(index, (choice, focus))| {
                    let row = div()
                        .id(("country", index))
                        .track_focus(focus)
                        .h(px(ROW))
                        .pl(px(7.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .hover(|row| row.bg(highlight))
                        .focus_visible(move |row| {
                            // Chrome's focus ring over the web's 5% fill: a 2px #3ea6ff band
                            // centered on the edge with a 1px white line outside it. The list
                            // clips its sides, as on the web. GPUI fills outer shadows edge to
                            // edge, so the menu color covers the blue under the fill.
                            row.bg(highlight).shadow(vec![
                                BoxShadow::new(px(0.), px(0.), theme.text).spread_radius(px(2.)),
                                BoxShadow::new(px(0.), px(0.), blue).spread_radius(px(1.)),
                                BoxShadow::new(px(0.), px(0.), menu),
                                BoxShadow::new(px(0.), px(0.), blue)
                                    .spread_radius(px(1.))
                                    .inset(),
                            ])
                        })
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
                    .h(px(64.))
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
                    .max_h(px(LIST_HEIGHT))
                    .py(px(8.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(rows),
            )
    }
}
