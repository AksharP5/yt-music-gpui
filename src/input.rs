// Adapted from the GPUI input example, Copyright Zed Industries.
// SPDX-License-Identifier: Apache-2.0

use std::ops::Range;

use crate::theme::Theme;
use gpui::{
    App, AvailableSpace, Bounds, ClipboardItem, Context, CursorStyle, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable,
    GlobalElementId, Hsla, KeyBinding, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PaintQuad, Pixels, Point, ScrollWheelEvent, ShapedLine, SharedString, Style,
    TextRun, UTF16Selection, UnderlineStyle, Window, WrappedLine, actions, div, fill, point,
    prelude::*, px, relative, size,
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
        Newline,
        Up,
        Down,
        SelectUp,
        SelectDown,
    ]
);

/// A multi-line field grows to this many rows, then scrolls.
const MAX_ROWS: usize = 5;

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
    /// Enter starts a new line and text wraps, as in a text area.
    multiline: bool,
    /// The wrapped rows of a multi-line field, as last painted.
    rows: Option<Rows>,
    scroll_y: Pixels,
    /// Whether the next paint scrolls a multi-line field to its caret.
    follow_caret: bool,
    /// Where Up and Down aim, kept across a run of vertical moves.
    goal_x: Option<Pixels>,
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
    // Later bindings win, so a multi-line field's Enter starts a new line.
    let multiline = Some("SearchInput && multiline");
    bindings.extend([
        KeyBinding::new("enter", Newline, multiline),
        KeyBinding::new("shift-enter", Newline, multiline),
        KeyBinding::new("secondary-enter", Submit, multiline),
        KeyBinding::new("up", Up, multiline),
        KeyBinding::new("down", Down, multiline),
        KeyBinding::new("shift-up", SelectUp, multiline),
        KeyBinding::new("shift-down", SelectDown, multiline),
    ]);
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
            // A text field is an ordinary Tab stop, as on the web.
            focus_handle: cx.focus_handle().tab_stop(true),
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
            multiline: false,
            rows: None,
            scroll_y: px(0.),
            follow_caret: true,
            goal_x: None,
        }
    }
    /// Let Enter start a new line and wrap the text, growing to a few rows.
    pub fn set_multiline(&mut self) {
        self.multiline = true;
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
            self.select_to(self.row_start(), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
        self.select_to(self.content.len(), cx)
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.row_start(), cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.row_end(), cx);
    }

    fn select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.row_start(), cx);
    }

    fn select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.row_end(), cx);
    }

    /// Where Home goes: the start of the caret's row, which is the whole text when it is one line.
    fn row_start(&self) -> usize {
        if !self.multiline {
            return 0;
        }
        let caret = self.content.floor_char_boundary(self.cursor_offset());
        // The last paint may predate a line break the user just inserted.
        let line_start = self
            .content
            .get(..caret)
            .and_then(|before_caret| before_caret.rfind('\n'))
            .map_or(0, |newline| newline + 1);
        self.rows.as_ref().map_or(line_start, |rows| {
            let wrapped_start = rows.rows[rows.row_of(caret)].start;
            line_start.max(self.content.floor_char_boundary(wrapped_start))
        })
    }

    fn row_end(&self) -> usize {
        match &self.rows {
            Some(rows) if self.multiline => {
                rows.last_index(&self.content, &rows.rows[rows.row_of(self.cursor_offset())])
            }
            _ => self.content.len(),
        }
    }

    fn newline(&mut self, _: &Newline, window: &mut Window, cx: &mut Context<Self>) {
        self.replace_text_in_range(None, "\n", window, cx);
    }

    fn up(&mut self, _: &Up, _: &mut Window, cx: &mut Context<Self>) {
        self.move_vertically(-1, false, cx);
    }

    fn down(&mut self, _: &Down, _: &mut Window, cx: &mut Context<Self>) {
        self.move_vertically(1, false, cx);
    }

    fn select_up(&mut self, _: &SelectUp, _: &mut Window, cx: &mut Context<Self>) {
        self.move_vertically(-1, true, cx);
    }

    fn select_down(&mut self, _: &SelectDown, _: &mut Window, cx: &mut Context<Self>) {
        self.move_vertically(1, true, cx);
    }

    /// Move the caret a row up or down, keeping its horizontal position across
    /// short rows. Past the first or last row it goes to the start or end.
    fn move_vertically(&mut self, delta: isize, select: bool, cx: &mut Context<Self>) {
        let Some(rows) = &self.rows else { return };
        let from = match (select, delta < 0) {
            (false, true) if !self.selected_range.is_empty() => self.selected_range.start,
            (false, false) if !self.selected_range.is_empty() => self.selected_range.end,
            _ => self.cursor_offset(),
        };
        let row = rows.row_of(from);
        let goal = self.goal_x.unwrap_or_else(|| rows.x(&rows.rows[row], from));
        let target = match row.checked_add_signed(delta) {
            Some(target) if target < rows.rows.len() => rows.index_at(&self.content, target, goal),
            _ if delta < 0 => 0,
            _ => self.content.len(),
        };
        if select {
            self.select_to(target, cx);
        } else {
            self.move_to(target, cx);
        }
        self.goal_x = Some(goal);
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
            let text = if self.multiline {
                text.replace("\r\n", "\n")
                    .replace(['\r'], "\n")
                    .replace('\t', " ")
            } else {
                text.replace(['\n', '\r', '\t'], " ")
            };
            self.typing = false;
            self.replace_text_in_range(None, &text, window, cx);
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

    /// The text to draw and its color: the placeholder while empty. Only line feeds
    /// break lines, so a carriage return draws as a space of the same length.
    fn display_text(&self, color: Hsla) -> (SharedString, Hsla) {
        if self.content.is_empty() {
            (self.placeholder.clone(), self.theme.muted)
        } else if self.content.contains('\r') {
            (self.content.replace('\r', " ").into(), color)
        } else {
            (self.content.clone(), color)
        }
    }

    fn on_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(rows), Some(bounds)) = (&self.rows, self.last_bounds) else {
            return;
        };
        let overflow = rows.height() - bounds.size.height;
        if overflow <= px(0.) {
            return;
        }
        let delta = event.delta.pixel_delta(window.line_height()).y;
        self.scroll_y = (self.scroll_y - delta).clamp(px(0.), overflow);
        self.follow_caret = false;
        cx.stop_propagation();
        cx.notify();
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
        self.goal_x = None;
        self.follow_caret = true;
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
        if let (Some(rows), Some(bounds)) = (&self.rows, &self.last_bounds)
            && self.multiline
        {
            return rows.index_for_point(
                &self.content,
                position - bounds.origin + point(px(0.), self.scroll_y),
            );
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
        self.goal_x = None;
        self.follow_caret = true;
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
        self.goal_x = None;
        self.follow_caret = true;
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
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = byte_range(&self.content, range_utf16);
        if let Some(rows) = self.rows.as_ref().filter(|_| self.multiline) {
            let line_height = window.line_height();
            let index = rows.row_of(range.start);
            let row = &rows.rows[index];
            let top = bounds.top() + line_height * index as f32 - self.scroll_y;
            return Some(Bounds::from_corners(
                point(bounds.left() + rows.x(row, range.start), top),
                point(
                    bounds.left() + rows.x(row, range.end.clamp(range.start, row.end)),
                    top + line_height,
                ),
            ));
        }
        let last_layout = self.last_layout.as_ref()?;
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
        if self.content.is_empty() {
            return Some(0);
        }
        if let Some(rows) = self.rows.as_ref().filter(|_| self.multiline) {
            let index = rows.index_for_point(
                &self.content,
                line_point + gpui::point(px(0.), self.scroll_y),
            );
            return Some(self.offset_to_utf16(index));
        }
        let last_layout = self.last_layout.as_ref()?;
        let utf8_index = last_layout.index_for_x(line_point.x + self.scroll_x)?;
        Some(self.offset_to_utf16(utf8_index))
    }
}

struct TextElement {
    input: Entity<SearchInput>,
}

struct PrepaintState {
    line: Option<ShapedLine>,
    rows: Option<Rows>,
    cursor: Option<PaintQuad>,
    selection: Vec<PaintQuad>,
    scroll_x: Pixels,
    scroll_y: Pixels,
}

/// A multi-line field's text as the rows it wraps to.
struct Rows {
    lines: Vec<WrappedLine>,
    /// Where each line of the text starts.
    starts: Vec<usize>,
    rows: Vec<Row>,
    line_height: Pixels,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Row {
    line: usize,
    start: usize,
    end: usize,
    /// Where the row starts in its line's unwrapped layout.
    start_x: Pixels,
    /// Whether the row's line continues on the next row.
    wrapped: bool,
}

impl Rows {
    fn new(lines: impl IntoIterator<Item = WrappedLine>, line_height: Pixels) -> Self {
        let lines: Vec<_> = lines.into_iter().collect();
        let mut starts = Vec::with_capacity(lines.len());
        let mut rows = Vec::new();
        let mut offset = 0;
        for (index, line) in lines.iter().enumerate() {
            starts.push(offset);
            let layout = &line.unwrapped_layout;
            let breaks = line
                .wrap_boundaries()
                .iter()
                .map(|boundary| layout.runs[boundary.run_ix].glyphs[boundary.glyph_ix].index);
            let mut start = 0;
            for end in breaks.map(Some).chain([None]) {
                let stop = end.unwrap_or(line.len());
                rows.push(Row {
                    line: index,
                    start: offset + start,
                    end: offset + stop,
                    start_x: layout.x_for_index(start),
                    wrapped: end.is_some(),
                });
                start = stop;
            }
            offset += line.len() + 1;
        }
        Self {
            lines,
            starts,
            rows,
            line_height,
        }
    }

    /// The row showing a caret at this offset. At a wrap, that's the start of the next row.
    fn row_of(&self, index: usize) -> usize {
        self.rows
            .iter()
            .rposition(|row| row.start <= index)
            .unwrap_or(0)
    }

    /// The caret's x offset within its row.
    fn x(&self, row: &Row, index: usize) -> Pixels {
        let start = self.starts[row.line];
        self.lines[row.line]
            .unwrapped_layout
            .x_for_index(index.clamp(row.start, row.end) - start)
            - row.start_x
    }

    /// The last caret offset on this row, before a wrap or a line break.
    fn last_index(&self, content: &str, row: &Row) -> usize {
        if row.wrapped {
            content.floor_char_boundary(row.end - 1).max(row.start)
        } else if content
            .as_bytes()
            .get(..=row.end)
            .is_some_and(|prefix| prefix.ends_with(b"\r\n"))
        {
            row.end - 1
        } else {
            row.end
        }
    }

    fn index_at(&self, content: &str, row: usize, x: Pixels) -> usize {
        let row = &self.rows[row];
        let index = self.starts[row.line]
            + self.lines[row.line]
                .unwrapped_layout
                .closest_index_for_x(row.start_x + x.max(px(0.)));
        index.clamp(row.start, self.last_index(content, row))
    }

    fn index_for_point(&self, content: &str, position: Point<Pixels>) -> usize {
        let row = ((position.y / self.line_height).max(0.) as usize).min(self.rows.len() - 1);
        self.index_at(content, row, position.x)
    }

    fn height(&self) -> Pixels {
        self.line_height * self.rows.len() as f32
    }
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
        let input = self.input.read(cx);
        if !input.multiline {
            style.size.height = window.line_height().into();
            return (window.request_layout(style, [], cx), ());
        }
        // A multi-line field is as tall as its wrapped text, up to MAX_ROWS.
        let (text, _) = input.display_text(input.theme.text);
        let text_style = window.text_style();
        let font = text_style.font();
        let font_size = text_style.font_size.to_pixels(window.rem_size());
        let line_height = window.line_height();
        let layout = window.request_measured_layout(style, move |known, available, window, _| {
            let width = known.width.or(match available.width {
                AvailableSpace::Definite(width) => Some(width),
                _ => None,
            });
            let run = TextRun {
                len: text.len(),
                font: font.clone(),
                color: gpui::black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let rows = window
                .text_system()
                .shape_text(text.clone(), font_size, &[run], width, None)
                .map_or(1, |lines| {
                    lines
                        .iter()
                        .map(|line| line.wrap_boundaries().len() + 1)
                        .sum()
                });
            size(
                width.unwrap_or_default(),
                line_height * rows.clamp(1, MAX_ROWS) as f32,
            )
        });
        (layout, ())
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

        let (display_text, text_color) = if input.multiline {
            input.display_text(style.color)
        } else if content.is_empty() {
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
        if input.multiline {
            let line_height = window.line_height();
            let lines = window
                .text_system()
                .shape_text(
                    display_text,
                    font_size,
                    &runs,
                    Some(bounds.size.width),
                    None,
                )
                .unwrap_or_default();
            let rows = Rows::new(lines, line_height);
            let caret_row = rows.row_of(cursor);
            let caret_top = line_height * caret_row as f32;
            let mut scroll_y = input.scroll_y;
            if input.follow_caret {
                scroll_y = scroll_y
                    .max(caret_top + line_height - bounds.size.height)
                    .min(caret_top);
            }
            let scroll_y = scroll_y.clamp(px(0.), (rows.height() - bounds.size.height).max(px(0.)));
            let top = bounds.top() - scroll_y;
            let selection = rows
                .rows
                .iter()
                .enumerate()
                .filter(|(_, row)| {
                    !selected_range.is_empty()
                        && selected_range.start <= row.end
                        && selected_range.end > row.start
                })
                .map(|(index, row)| {
                    let start = selected_range.start.max(row.start);
                    let end = selected_range.end.min(row.end);
                    // A selected line break shows as a sliver past the row's text.
                    let line_break = if selected_range.end > row.end && !row.wrapped {
                        px(6.)
                    } else {
                        px(0.)
                    };
                    let row_top = top + line_height * index as f32;
                    fill(
                        Bounds::from_corners(
                            point(bounds.left() + rows.x(row, start), row_top),
                            point(
                                bounds.left() + rows.x(row, end) + line_break,
                                row_top + line_height,
                            ),
                        ),
                        input.theme.text_selection,
                    )
                })
                .collect();
            let cursor = selected_range.is_empty().then(|| {
                fill(
                    Bounds::new(
                        point(
                            bounds.left() + rows.x(&rows.rows[caret_row], cursor),
                            top + caret_top,
                        ),
                        size(px(2.), line_height),
                    ),
                    input.theme.text,
                )
            });
            return PrepaintState {
                line: None,
                rows: Some(rows),
                cursor,
                selection,
                scroll_x: px(0.),
                scroll_y,
            };
        }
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
            rows: None,
            cursor,
            selection: selection.into_iter().collect(),
            scroll_x,
            scroll_y: px(0.),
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
        for selection in prepaint.selection.drain(..) {
            window.paint_quad(selection)
        }
        if let Some(rows) = prepaint.rows.take() {
            let line_height = window.line_height();
            let mut first_row = 0;
            for line in &rows.lines {
                let origin = point(
                    bounds.left(),
                    bounds.top() - prepaint.scroll_y + line_height * first_row as f32,
                );
                if let Err(error) =
                    line.paint(origin, line_height, gpui::TextAlign::Left, None, window, cx)
                {
                    eprintln!("Could not draw the text: {error:#}");
                }
                first_row += line.wrap_boundaries().len() + 1;
            }
            if focus_handle.is_focused(window)
                && let Some(cursor) = prepaint.cursor.take()
            {
                window.paint_quad(cursor);
            }
            self.input.update(cx, |input, _| {
                input.rows = Some(rows);
                input.last_bounds = Some(bounds);
                input.scroll_y = prepaint.scroll_y;
                input.follow_caret = false;
            });
            return;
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
            .key_context(if self.multiline {
                "SearchInput multiline"
            } else {
                "SearchInput"
            })
            .track_focus(&self.focus_handle(cx))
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
            .on_action(cx.listener(Self::newline))
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .on_action(cx.listener(Self::select_up))
            .on_action(cx.listener(Self::select_down))
            .when(self.multiline, |field| {
                field.on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
            })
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
                    .when(!self.multiline, |text| text.h(px(24.)))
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

/// Wrap real shaped text and move the caret through it as Up, Down, Home and End do.
#[cfg(all(test, unix))]
pub(crate) fn check_multiline(window: &mut Window, cx: &mut App) {
    const FIRST: &str = "one two three four five six";
    const TEXT: &str = "one two three four five six\nseven";
    const FOUR: usize = "one two three ".len();
    fn caret(input: &mut SearchInput, delta: isize, cx: &mut Context<SearchInput>) -> usize {
        input.move_vertically(delta, false, cx);
        input.cursor_offset()
    }
    let style = window.text_style();
    let font_size = style.font_size.to_pixels(window.rem_size());
    let run = |text: &str| TextRun {
        len: text.len(),
        font: style.font(),
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    // Just wide enough for "one two three ", so "four" starts the second row.
    let width = window
        .text_system()
        .shape_line(FIRST.into(), font_size, &[run(FIRST)], None)
        .x_for_index(FOUR)
        + px(1.);
    let lines = window
        .text_system()
        .shape_text(TEXT.into(), font_size, &[run(TEXT)], Some(width), None)
        .unwrap_or_default();
    let rows = Rows::new(lines, px(24.));
    assert_eq!(
        rows.rows
            .iter()
            .map(|row| (row.start..row.end, row.wrapped))
            .collect::<Vec<_>>(),
        [
            (0..FOUR, true),
            (FOUR..FIRST.len(), false),
            (FIRST.len() + 1..TEXT.len(), false)
        ],
        "The first line wraps before \"four\" and the line break starts a third row"
    );
    cx.new(SearchInput::new).update(cx, |input, cx| {
        input.set_multiline();
        input.set_value(TEXT.into(), cx);
        input.rows = Some(rows);
        let row_of =
            |input: &SearchInput, index| input.rows.as_ref().map(|rows| rows.row_of(index));
        input.move_to(2, cx);
        let down = caret(input, 1, cx);
        assert_eq!(
            row_of(input, down),
            Some(1),
            "Down moves to the wrapped row"
        );
        let down = caret(input, 1, cx);
        assert_eq!(row_of(input, down), Some(2), "Down crosses the line break");
        assert_eq!(
            caret(input, 1, cx),
            TEXT.len(),
            "Down on the last row goes to the end"
        );
        input.move_to(2, cx);
        caret(input, 1, cx);
        caret(input, 1, cx);
        caret(input, -1, cx);
        assert_eq!(
            caret(input, -1, cx),
            2,
            "Up and Down keep the caret's column"
        );
        assert_eq!(
            caret(input, -1, cx),
            0,
            "Up on the first row goes to the start"
        );
        assert_eq!(input.row_end(), FOUR - 1, "End stays on a wrapped row");
        input.move_to(FOUR + 2, cx);
        assert_eq!(
            input.row_start(),
            FOUR,
            "Home goes to the start of the caret's row"
        );
        assert_eq!(
            input.row_end(),
            FIRST.len(),
            "End stops before the line break"
        );
        input.move_vertically(1, true, cx);
        assert_eq!(input.selected_range.start, FOUR + 2);
        assert!(
            input.selected_range.end > FIRST.len(),
            "Shift+Down selects across the line break"
        );
        input.move_to(TEXT.len(), cx);
        input.delete_to_start(&DeleteToStart, window, cx);
        assert_eq!(input.value(), format!("{FIRST}\n"));

        input.set_value(TEXT.into(), cx);
        input.newline(&Newline, window, cx);
        input.delete_to_start(&DeleteToStart, window, cx);
        assert_eq!(input.value(), format!("{TEXT}\n"));
    });
}

#[cfg(test)]
mod tests {
    use super::{next_word, previous_word, word_at};

    #[test]
    fn enter_starts_a_line_only_in_a_multi_line_field() {
        use gpui::{KeyContext, Keymap, Keystroke};

        let keymap = Keymap::new(super::bindings());
        let page = KeyContext::parse("Music").unwrap();
        let single = [page.clone(), KeyContext::parse("SearchInput").unwrap()];
        let multi = [page, KeyContext::parse("SearchInput multiline").unwrap()];
        let action = |keys: &str, context: &[KeyContext]| {
            let (bindings, _) =
                keymap.bindings_for_input(&[Keystroke::parse(keys).unwrap()], context);
            bindings.first().map(|binding| binding.action().name())
        };
        assert_eq!(action("enter", &single), Some("text_input::Submit"));
        assert_eq!(
            action("up", &single),
            None,
            "Up in the search box is the page's"
        );
        for (keys, expected) in [
            ("enter", "Newline"),
            ("shift-enter", "Newline"),
            ("secondary-enter", "Submit"),
            ("up", "Up"),
            ("down", "Down"),
            ("shift-up", "SelectUp"),
            ("shift-down", "SelectDown"),
            ("escape", "Blur"),
        ] {
            assert_eq!(
                action(keys, &multi),
                Some(format!("text_input::{expected}").as_str()),
                "{keys} in a multi-line field"
            );
        }
    }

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
