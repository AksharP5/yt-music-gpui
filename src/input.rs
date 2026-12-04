// Adapted from the GPUI input example, Copyright Zed Industries.
// SPDX-License-Identifier: Apache-2.0

use std::ops::Range;

use crate::theme::Theme;
use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, KeyBinding,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point,
    ShapedLine, SharedString, Style, TextRun, UTF16Selection, UnderlineStyle, Window, actions, div,
    fill, point, prelude::*, px, relative, size,
};
use unicode_segmentation::*;

pub(crate) const SHORTCUT_MODIFIER: &str = if cfg!(target_os = "macos") {
    "CMD"
} else {
    "CTRL"
};

actions!(
    text_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        DeleteWordLeft,
        DeleteWordRight,
        DeleteToStart,
        SelectAll,
        Home,
        End,
        SelectHome,
        SelectEnd,
        ShowCharacterPalette,
        Paste,
        Cut,
        Copy,
        Undo,
        Redo,
        Submit,
        Blur,
    ]
);

pub struct SearchInput {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    /// Text and selection before each edit, newest last, for Undo and Redo.
    undo: Vec<(SharedString, Range<usize>)>,
    redo: Vec<(SharedString, Range<usize>)>,
    /// Whether the last edit inserted text at the caret, so more typing joins its undo step.
    typing: bool,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    is_selecting: bool,
    scroll_x: Pixels,
    text_size: Pixels,
    theme: Theme,
}

pub enum InputEvent {
    Submit,
    Changed,
    Blur,
}
impl EventEmitter<InputEvent> for SearchInput {}

pub fn init(cx: &mut App) {
    cx.bind_keys(bindings());
}

fn bindings() -> Vec<KeyBinding> {
    let mut bindings = vec![
        KeyBinding::new("backspace", Backspace, Some("SearchInput")),
        KeyBinding::new("delete", Delete, Some("SearchInput")),
        KeyBinding::new("left", Left, Some("SearchInput")),
        KeyBinding::new("right", Right, Some("SearchInput")),
        KeyBinding::new("shift-left", SelectLeft, Some("SearchInput")),
        KeyBinding::new("shift-right", SelectRight, Some("SearchInput")),
        KeyBinding::new("ctrl-left", WordLeft, Some("SearchInput")),
        KeyBinding::new("ctrl-right", WordRight, Some("SearchInput")),
        KeyBinding::new("ctrl-shift-left", SelectWordLeft, Some("SearchInput")),
        KeyBinding::new("ctrl-shift-right", SelectWordRight, Some("SearchInput")),
        KeyBinding::new("ctrl-backspace", DeleteWordLeft, Some("SearchInput")),
        KeyBinding::new("ctrl-delete", DeleteWordRight, Some("SearchInput")),
        KeyBinding::new("secondary-a", SelectAll, Some("SearchInput")),
        KeyBinding::new("secondary-v", Paste, Some("SearchInput")),
        KeyBinding::new("secondary-c", Copy, Some("SearchInput")),
        KeyBinding::new("secondary-x", Cut, Some("SearchInput")),
        KeyBinding::new("secondary-z", Undo, Some("SearchInput")),
        KeyBinding::new("secondary-shift-z", Redo, Some("SearchInput")),
        KeyBinding::new("home", Home, Some("SearchInput")),
        KeyBinding::new("end", End, Some("SearchInput")),
        KeyBinding::new("shift-home", SelectHome, Some("SearchInput")),
        KeyBinding::new("shift-end", SelectEnd, Some("SearchInput")),
        KeyBinding::new("enter", Submit, Some("SearchInput")),
        KeyBinding::new("escape", Blur, Some("SearchInput")),
    ];
    if !cfg!(target_os = "macos") {
        bindings.push(KeyBinding::new("ctrl-y", Redo, Some("SearchInput")));
    }
    // Mac text fields move and delete by word with Option and to the line's ends with
    // Command. Outside text, Option and an arrow still go back or forward.
    if cfg!(target_os = "macos") {
        bindings.extend([
            KeyBinding::new("alt-left", WordLeft, Some("SearchInput")),
            KeyBinding::new("alt-right", WordRight, Some("SearchInput")),
            KeyBinding::new("alt-shift-left", SelectWordLeft, Some("SearchInput")),
            KeyBinding::new("alt-shift-right", SelectWordRight, Some("SearchInput")),
            KeyBinding::new("alt-backspace", DeleteWordLeft, Some("SearchInput")),
            KeyBinding::new("alt-delete", DeleteWordRight, Some("SearchInput")),
            KeyBinding::new("cmd-left", Home, Some("SearchInput")),
            KeyBinding::new("cmd-right", End, Some("SearchInput")),
            KeyBinding::new("cmd-shift-left", SelectHome, Some("SearchInput")),
            KeyBinding::new("cmd-shift-right", SelectEnd, Some("SearchInput")),
            KeyBinding::new("cmd-backspace", DeleteToStart, Some("SearchInput")),
        ]);
    }
    bindings
}

impl SearchInput {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            content: "".into(),
            placeholder: "Search songs, albums, artists, podcasts".into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            undo: Vec::new(),
            redo: Vec::new(),
            typing: false,
            last_layout: None,
            last_bounds: None,
            is_selecting: false,
            scroll_x: px(0.),
            text_size: px(16.),
            theme: Theme::load(),
        }
    }
    pub fn set_placeholder(
        &mut self,
        placeholder: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.placeholder = placeholder.into();
        cx.notify();
    }
    pub fn set_text_size(&mut self, size: Pixels) {
        self.text_size = size;
    }
    pub fn value(&self) -> &str {
        &self.content
    }
    pub fn set_value(&mut self, value: String, cx: &mut Context<Self>) {
        self.content = value.into();
        self.selected_range = self.content.len()..self.content.len();
        self.selection_reversed = false;
        self.marked_range = None;
        // As in a browser, text the app sets starts a new undo history.
        self.undo.clear();
        self.redo.clear();
        self.typing = false;
        cx.notify();
    }
    fn submit(&mut self, _: &Submit, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(InputEvent::Submit);
    }
    fn blur(&mut self, _: &Blur, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(InputEvent::Blur);
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx)
        }
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), cx);
        } else {
            self.move_to(self.selected_range.end, cx)
        }
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), cx);
    }

    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(previous_word(&self.content, self.cursor_offset()), cx);
    }

    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(next_word(&self.content, self.cursor_offset()), cx);
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(previous_word(&self.content, self.cursor_offset()), cx);
    }

    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(next_word(&self.content, self.cursor_offset()), cx);
    }

    fn delete_word_left(
        &mut self,
        _: &DeleteWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_range.is_empty() {
            self.select_to(previous_word(&self.content, self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete_word_right(
        &mut self,
        _: &DeleteWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_range.is_empty() {
            self.select_to(next_word(&self.content, self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete_to_start(&mut self, _: &DeleteToStart, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(0, cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
        self.select_to(self.content.len(), cx)
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), cx);
    }

    fn select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(0, cx);
    }

    fn select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.content.len(), cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let prev = self.previous_boundary(self.cursor_offset());
            if self.cursor_offset() == prev {
                window.play_system_bell();
                return;
            }
            self.select_to(prev, cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let next = self.next_boundary(self.cursor_offset());
            if self.cursor_offset() == next {
                window.play_system_bell();
                return;
            }
            self.select_to(next, cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        self.is_selecting = true;

        let offset = self.index_for_mouse_position(event.position);
        if event.click_count >= 3 {
            self.selected_range = 0..self.content.len();
            self.selection_reversed = false;
            cx.notify();
        } else if event.click_count == 2 {
            self.selected_range = word_at(&self.content, offset);
            self.selection_reversed = false;
            cx.notify();
        } else if event.modifiers.shift {
            self.select_to(offset, cx);
        } else {
            self.move_to(offset, cx)
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        }
    }

    fn show_character_palette(
        &mut self,
        _: &ShowCharacterPalette,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        window.show_character_palette();
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.typing = false;
            self.replace_text_in_range(None, &text.replace(['\n', '\r', '\t'], " "), window, cx);
            self.typing = false;
        }
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = self.undo.pop() {
            let current = self.restore(state);
            self.redo.push(current);
            cx.emit(InputEvent::Changed);
            cx.notify();
        }
    }

    fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = self.redo.pop() {
            let current = self.restore(state);
            self.undo.push(current);
            cx.emit(InputEvent::Changed);
            cx.notify();
        }
    }

    /// Show an earlier text and selection, returning the one it replaced.
    fn restore(
        &mut self,
        (content, selected_range): (SharedString, Range<usize>),
    ) -> (SharedString, Range<usize>) {
        let current = (
            std::mem::replace(&mut self.content, content),
            std::mem::replace(&mut self.selected_range, selected_range),
        );
        self.selection_reversed = false;
        self.marked_range = None;
        self.typing = false;
        current
    }

    /// Save the text before an edit. A run of typing and an IME composition each form
    /// one step, as in a browser's text field.
    fn remember(&mut self, join_typing: bool) {
        if self.marked_range.is_some() || (join_typing && self.typing) {
            return;
        }
        self.redo.clear();
        if self
            .undo
            .last()
            .is_none_or(|(content, _)| *content != self.content)
        {
            self.undo
                .push((self.content.clone(), self.selected_range.clone()));
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        }
    }
    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
            self.replace_text_in_range(None, "", window, cx)
        }
    }

    fn selected_text(&self) -> Option<&str> {
        self.content
            .get(self.selected_range.clone())
            .filter(|text| !text.is_empty())
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        self.typing = false;
        cx.notify()
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }

        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return 0;
        };
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() {
            return self.content.len();
        }
        line.closest_index_for_x(position.x - bounds.left() + self.scroll_x)
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.typing = false;
        if self.selection_reversed {
            self.selected_range.start = offset
        } else {
            self.selected_range.end = offset
        };
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        cx.notify()
    }

    /// Replace an explicit document range, the current composition, or the selection.
    /// Return the byte range occupied by the inserted text.
    fn replace(&mut self, range_utf16: Option<Range<usize>>, text: &str) -> Option<Range<usize>> {
        let range = range_utf16
            .map(|range| byte_range(&self.content, range))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        let before = self.content.get(..range.start)?;
        let after = self.content.get(range.end..)?;
        self.content = format!("{before}{text}{after}").into();
        Some(range.start..range.start + text.len())
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let (prefix, _) = self
            .content
            .split_at(self.content.ceil_char_boundary(offset));
        prefix.encode_utf16().count()
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(idx, _)| (idx < offset).then_some(idx))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }
}

impl EntityInputHandler for SearchInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = byte_range(&self.content, range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        self.content.get(range).map(str::to_owned)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let insertion = range_utf16.is_none() && !new_text.is_empty();
        self.remember(insertion && self.selected_range.is_empty());
        let Some(inserted) = self.replace(range_utf16, new_text) else {
            return;
        };
        self.typing = insertion;
        self.selected_range = inserted.end..inserted.end;
        self.marked_range = None;
        self.selection_reversed = false;
        cx.emit(InputEvent::Changed);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remember(false);
        let Some(inserted) = self.replace(range_utf16, new_text) else {
            return;
        };
        self.selected_range = match new_selected_range_utf16 {
            Some(range) => {
                let relative = byte_range(new_text, range);
                inserted.start + relative.start..inserted.start + relative.end
            }
            None => inserted.end..inserted.end,
        };
        self.marked_range = (!inserted.is_empty()).then_some(inserted);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let last_layout = self.last_layout.as_ref()?;
        let range = byte_range(&self.content, range_utf16);
        Some(Bounds::from_corners(
            point(
                bounds.left() + last_layout.x_for_index(range.start) - self.scroll_x,
                bounds.top(),
            ),
            point(
                bounds.left() + last_layout.x_for_index(range.end) - self.scroll_x,
                bounds.bottom(),
            ),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let line_point = self.last_bounds?.localize(&point)?;
        let last_layout = self.last_layout.as_ref()?;

        if self.content.is_empty() {
            return Some(0);
        }
        let utf8_index = last_layout.index_for_x(line_point.x + self.scroll_x)?;
        Some(self.offset_to_utf16(utf8_index))
    }
}

struct TextElement {
    input: Entity<SearchInput>,
}

struct PrepaintState {
    line: Option<ShapedLine>,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
    scroll_x: Pixels,
}

impl IntoElement for TextElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let content = input.content.clone();
        let selected_range = input.selected_range.clone();
        let cursor = input.cursor_offset();
        let style = window.text_style();

        let (display_text, text_color) = if content.is_empty() {
            (input.placeholder.clone(), input.theme.muted)
        } else if content.contains(['\n', '\r']) {
            // One line can't break, so line breaks show as spaces; the value keeps them.
            (content.replace(['\n', '\r'], " ").into(), style.color)
        } else {
            (content, style.color)
        };

        let run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color: text_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = if let Some(marked_range) = input.marked_range.as_ref() {
            vec![
                TextRun {
                    len: marked_range.start,
                    ..run.clone()
                },
                TextRun {
                    len: marked_range.end - marked_range.start,
                    underline: Some(UnderlineStyle {
                        color: Some(run.color),
                        thickness: px(1.0),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: display_text.len() - marked_range.end,
                    ..run
                },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect()
        } else {
            vec![run]
        };

        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(display_text, font_size, &runs, None);

        let cursor_pos = line.x_for_index(cursor);
        let width = (bounds.size.width - px(2.)).max(px(0.));
        let scroll_x = input
            .scroll_x
            .max(cursor_pos - width)
            .min(cursor_pos)
            .max(px(0.));
        let left = bounds.left() - scroll_x;
        let (selection, cursor) = if selected_range.is_empty() {
            (
                None,
                Some(fill(
                    Bounds::new(
                        point(left + cursor_pos, bounds.top()),
                        size(px(2.), bounds.bottom() - bounds.top()),
                    ),
                    input.theme.text,
                )),
            )
        } else {
            (
                Some(fill(
                    Bounds::from_corners(
                        point(left + line.x_for_index(selected_range.start), bounds.top()),
                        point(left + line.x_for_index(selected_range.end), bounds.bottom()),
                    ),
                    input.theme.text_selection,
                )),
                None,
            )
        };
        PrepaintState {
            line: Some(line),
            cursor,
            selection,
            scroll_x,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        if let Some(selection) = prepaint.selection.take() {
            window.paint_quad(selection)
        }
        let Some(line) = prepaint.line.take() else {
            return;
        };
        if let Err(error) = line.paint(
            point(bounds.left() - prepaint.scroll_x, bounds.top()),
            window.line_height(),
            gpui::TextAlign::Left,
            None,
            window,
            cx,
        ) {
            eprintln!("Could not draw the search text: {error:#}");
        }

        if focus_handle.is_focused(window)
            && let Some(cursor) = prepaint.cursor.take()
        {
            window.paint_quad(cursor);
        }

        self.input.update(cx, |input, _cx| {
            input.last_layout = Some(line);
            input.last_bounds = Some(bounds);
            input.scroll_x = prepaint.scroll_x;
        });
    }
}

impl Render for SearchInput {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .key_context("SearchInput")
            .track_focus(&self.focus_handle(cx))
            .tab_index(0)
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::delete_word_left))
            .on_action(cx.listener(Self::delete_word_right))
            .on_action(cx.listener(Self::delete_to_start))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::show_character_palette))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::blur))
            .w_full()
            .overflow_hidden()
            .text_color(self.theme.text)
            .line_height(px(24.))
            .text_size(self.text_size)
            .child(
                div()
                    .w_full()
                    .h(px(24.))
                    .child(TextElement { input: cx.entity() }),
            )
    }
}

impl Focusable for SearchInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Platform offsets inside a surrogate pair round up to the next scalar boundary.
fn byte_range(text: &str, utf16: Range<usize>) -> Range<usize> {
    let byte_offset = |offset| {
        let mut units = 0;
        for (byte, ch) in text.char_indices() {
            if units >= offset {
                return byte;
            }
            units += ch.len_utf16();
        }
        text.len()
    };
    byte_offset(utf16.start)..byte_offset(utf16.end)
}

fn previous_word(text: &str, offset: usize) -> usize {
    text.unicode_word_indices()
        .rev()
        .find_map(|(start, _)| (start < offset).then_some(start))
        .unwrap_or(0)
}

fn next_word(text: &str, offset: usize) -> usize {
    text.unicode_word_indices()
        .find_map(|(start, word)| {
            let end = start + word.len();
            (end > offset).then_some(end)
        })
        .unwrap_or(text.len())
}

fn word_at(text: &str, offset: usize) -> Range<usize> {
    let offset = offset.min(text.len().saturating_sub(1));
    text.split_word_bound_indices()
        .find_map(|(start, word)| {
            let end = start + word.len();
            (offset < end).then_some(start..end)
        })
        .unwrap_or(text.len()..text.len())
}

#[cfg(all(test, unix))]
pub(crate) fn check_composition(window: &mut Window, cx: &mut App) {
    cx.new(SearchInput::new).update(cx, |input, cx| {
        input.set_value("one XX end".into(), cx);
        input.replace_and_mark_text_in_range(Some(4..6), "𝄞e\u{301}", Some(1..3), window, cx);
        assert_eq!(input.value(), "one 𝄞e\u{301} end");
        assert_eq!(input.marked_text_range(window, cx), Some(4..8));
        assert_eq!(input.selected_text(), Some("e"));

        input.replace_and_mark_text_in_range(None, "京𝄞", Some(1..3), window, cx);
        assert_eq!(input.value(), "one 京𝄞 end");
        assert_eq!(input.selected_text(), Some("𝄞"));
        input.replace_text_in_range(None, "ok", window, cx);
        assert_eq!(input.value(), "one ok end");
        assert_eq!(input.marked_text_range(window, cx), None);
    });
}

#[cfg(test)]
mod tests {
    use super::{next_word, previous_word, word_at};

    #[test]
    fn word_navigation_uses_unicode_boundaries_and_skips_separators() {
        let text = "Beyoncé,  déjà vu";
        assert_eq!(previous_word(text, text.len()), 18);
        assert_eq!(previous_word(text, 18), 11);
        assert_eq!(previous_word(text, 11), 0);
        assert_eq!(previous_word(text, 0), 0);
        assert_eq!(next_word(text, 0), 8);
        assert_eq!(next_word(text, 8), 17);
        assert_eq!(next_word(text, 17), text.len());
        assert_eq!(next_word(text, text.len()), text.len());
    }

    #[test]
    fn double_click_selects_a_whole_word_without_splitting_unicode() {
        let text = "Beyoncé, déjà";
        assert_eq!(word_at(text, 4), 0..8);
        assert_eq!(word_at(text, 8), 8..9);
        assert_eq!(word_at(text, 11), 10..16);
        assert_eq!(word_at(text, text.len()), 10..16);
        assert_eq!(word_at("", 0), 0..0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_option_and_command_keys_edit_text_and_leave_back_to_the_page() {
        use gpui::{KeyContext, Keymap, Keystroke};

        let keymap = Keymap::new(super::bindings());
        let page = [KeyContext::parse("Music").unwrap()];
        let field = [page[0].clone(), KeyContext::parse("SearchInput").unwrap()];
        let action = |keys: &str, context: &[KeyContext]| {
            let keystroke = Keystroke::parse(keys).unwrap();
            let (bindings, _) = keymap.bindings_for_input(&[keystroke], context);
            bindings.first().map(|binding| binding.action().name())
        };
        for (keys, expected) in [
            ("alt-left", "WordLeft"),
            ("alt-right", "WordRight"),
            ("alt-shift-left", "SelectWordLeft"),
            ("alt-shift-right", "SelectWordRight"),
            ("alt-backspace", "DeleteWordLeft"),
            ("alt-delete", "DeleteWordRight"),
            ("cmd-left", "Home"),
            ("cmd-right", "End"),
            ("cmd-shift-left", "SelectHome"),
            ("cmd-shift-right", "SelectEnd"),
            ("cmd-backspace", "DeleteToStart"),
        ] {
            assert_eq!(
                action(keys, &field),
                Some(format!("text_input::{expected}").as_str()),
                "{keys} in a text field"
            );
        }
        // An unhandled key reaches the page, where Option and an arrow go back or forward.
        assert_eq!(action("alt-left", &page), None);
        assert_eq!(action("alt-right", &page), None);
    }
}
