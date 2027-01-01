// Adapted from the GPUI input example, Copyright Zed Industries.
// SPDX-License-Identifier: Apache-2.0

use std::ops::{Range, RangeInclusive};

use crate::app::{direction_mark, editor_rows};
use crate::theme::Theme;
use gpui::{
    App, AvailableSpace, Bounds, ClipboardItem, Context, CursorStyle, DispatchPhase, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable,
    GlobalElementId, Hsla, KeyBinding, LayoutId, LineLayout, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Role, ScrollEvent, ShapedLine,
    SharedString, Style, Subscription, TextRun, UTF16Selection, UnderlineStyle, Window,
    WrappedLine, actions, div, fill, point, prelude::*, px, relative, size,
};
use unicode_segmentation::*;

/// GPUI's static key parsers reject the `secondary-` alias, so this spells out the
/// platform's secondary modifier: Cmd on macOS, Ctrl elsewhere.
macro_rules! secondary {
    ($keys:literal) => {
        if cfg!(target_os = "macos") {
            concat!("cmd-", $keys)
        } else {
            concat!("ctrl-", $keys)
        }
    };
}
#[cfg(all(test, unix))]
pub(crate) use secondary;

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
        LineLeft,
        LineRight,
        SelectLineLeft,
        SelectLineRight,
        TextStart,
        TextEnd,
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

const SEARCH_HINT: &str = "Search songs, albums, artists, podcasts";

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditRun {
    Typing,
    Deleting,
}

struct Edit {
    range: Range<usize>,
    text: String,
    selection: Range<usize>,
    reversed: bool,
}

impl Edit {
    fn leaves_text_unchanged(&self, content: &str) -> bool {
        content.get(self.range.clone()) == Some(self.text.as_str())
    }
}

pub struct SearchInput {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    placeholder_color: Hsla,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    hide_marked_cursor: bool,
    /// Inverse edits with the original selection, newest last.
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    /// Consecutive typing or one held deletion key forms one undo step.
    edit_run: Option<EditRun>,
    activation: Option<Subscription>,
    last_bounds: Option<Bounds<Pixels>>,
    ime_caret: Option<Bounds<Pixels>>,
    is_selecting: bool,
    scroll: Point<Pixels>,
    text_size: Pixels,
    line_height: Pixels,
    /// The text and caret color.
    color: Hsla,
    /// Selectable and copyable, but typing, pasting and deleting change nothing.
    read_only: bool,
    /// The characters typing and pasting may insert; the rest are dropped.
    allowed: Option<fn(char) -> bool>,
    theme: Theme,
    /// Enter starts a new line and text wraps, as in a text area.
    multiline: bool,
    /// The text layout the user last saw.
    rows: Option<Rows>,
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

pub(crate) fn bindings() -> Vec<KeyBinding> {
    let mut bindings = vec![
        KeyBinding::new("backspace", Backspace, Some("SearchInput")),
        KeyBinding::new("shift-backspace", Backspace, Some("SearchInput")),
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
        KeyBinding::new(secondary!("a"), SelectAll, Some("SearchInput")),
        KeyBinding::new(secondary!("v"), Paste, Some("SearchInput")),
        KeyBinding::new(secondary!("c"), Copy, Some("SearchInput")),
        KeyBinding::new(secondary!("x"), Cut, Some("SearchInput")),
        KeyBinding::new(secondary!("z"), Undo, Some("SearchInput")),
        KeyBinding::new(secondary!("shift-z"), Redo, Some("SearchInput")),
        KeyBinding::new("home", Home, Some("SearchInput")),
        KeyBinding::new("end", End, Some("SearchInput")),
        KeyBinding::new("shift-home", SelectHome, Some("SearchInput")),
        KeyBinding::new("shift-end", SelectEnd, Some("SearchInput")),
        KeyBinding::new("enter", Submit, Some("SearchInput")),
        KeyBinding::new("escape", Blur, Some("SearchInput")),
    ];
    if !cfg!(target_os = "macos") {
        bindings.extend([
            KeyBinding::new("ctrl-y", Redo, Some("SearchInput")),
            KeyBinding::new("shift-insert", Paste, Some("SearchInput")),
            KeyBinding::new("ctrl-insert", Copy, Some("SearchInput")),
            KeyBinding::new("shift-delete", Cut, Some("SearchInput")),
        ]);
    }
    // Later bindings win, so a multi-line field's Enter starts a new line.
    let multiline = Some("SearchInput && multiline");
    bindings.extend([
        KeyBinding::new("enter", Newline, multiline),
        KeyBinding::new("shift-enter", Newline, multiline),
        KeyBinding::new(secondary!("enter"), Submit, multiline),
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
            KeyBinding::new("cmd-left", LineLeft, Some("SearchInput")),
            KeyBinding::new("cmd-right", LineRight, Some("SearchInput")),
            KeyBinding::new("cmd-shift-left", SelectLineLeft, Some("SearchInput")),
            KeyBinding::new("cmd-shift-right", SelectLineRight, Some("SearchInput")),
            KeyBinding::new("cmd-backspace", DeleteToStart, Some("SearchInput")),
            KeyBinding::new("cmd-up", TextStart, Some("SearchInput")),
            KeyBinding::new("cmd-down", TextEnd, Some("SearchInput")),
        ]);
    }
    bindings
}

impl SearchInput {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let theme = Theme::load();
        Self {
            // A text field is an ordinary Tab stop, as on the web.
            focus_handle: cx.focus_handle().tab_stop(true),
            content: "".into(),
            placeholder: SEARCH_HINT.into(),
            placeholder_color: theme.muted,
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            hide_marked_cursor: false,
            undo: Vec::new(),
            redo: Vec::new(),
            edit_run: None,
            activation: None,
            last_bounds: None,
            ime_caret: None,
            is_selecting: false,
            scroll: point(px(0.), px(0.)),
            text_size: px(16.),
            line_height: px(24.),
            color: theme.text,
            read_only: false,
            allowed: None,
            theme,
            multiline: false,
            rows: None,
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
    pub fn set_placeholder_color(&mut self, color: impl Into<Hsla>) {
        self.placeholder_color = color.into();
    }
    pub fn set_text_size(&mut self, size: Pixels) {
        self.text_size = size;
    }
    pub fn set_line_height(&mut self, height: Pixels) {
        self.line_height = height;
    }
    pub fn set_color(&mut self, color: impl Into<Hsla>) {
        self.color = color.into();
    }
    pub fn set_read_only(&mut self) {
        self.read_only = true;
    }
    pub fn set_allowed(&mut self, allowed: fn(char) -> bool) {
        self.allowed = Some(allowed);
    }
    /// Select the whole text with the caret at its start, so text too long to fit
    /// keeps its start in view, as a browser's `select()` does.
    pub fn select_all_text(&mut self, cx: &mut Context<Self>) {
        self.selected_range = 0..self.content.len();
        self.selection_reversed = true;
        cx.notify();
    }
    pub fn value(&self) -> &str {
        &self.content
    }
    /// How far a single-line field has scrolled its text left.
    #[cfg(all(test, unix))]
    pub(crate) fn scroll_x(&self) -> Pixels {
        self.scroll.x
    }
    /// Where the text is drawn, and what is selected in it.
    #[cfg(all(test, unix))]
    pub(crate) fn drawn_selection(&self) -> (Bounds<Pixels>, String) {
        let selected = self.selected_text().unwrap_or_default().to_owned();
        (self.last_bounds.unwrap_or_default(), selected)
    }
    pub fn set_value(&mut self, value: String, cx: &mut Context<Self>) {
        self.content = value.into();
        // A read-only field, like the Share link, shows the start of text too long to fit.
        let caret = if self.read_only {
            0
        } else {
            self.content.len()
        };
        self.selected_range = caret..caret;
        self.selection_reversed = false;
        self.marked_range = None;
        // As in a browser, text the app sets starts a new undo history.
        self.undo.clear();
        self.redo.clear();
        self.edit_run = None;
        cx.notify();
    }
    /// Resume in another window without a suggestion preview or an unfinished IME edit.
    pub(crate) fn resume_edit(&mut self, typed: &str, cx: &mut Context<Self>) {
        if self.marked_range.is_some()
            && let Some(original) = self.undo.pop()
        {
            self.restore(original);
        }
        if self.value() != typed {
            self.set_value(typed.to_owned(), cx);
        }
        self.edit_run = None;
        self.activation = None;
        self.is_selecting = false;
        self.last_bounds = None;
        self.ime_caret = None;
        self.rows = None;
    }
    fn submit(&mut self, _: &Submit, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(InputEvent::Submit);
    }
    fn blur(&mut self, _: &Blur, _: &mut Window, cx: &mut Context<Self>) {
        self.edit_run = None;
        cx.emit(InputEvent::Blur);
    }

    fn paragraph_start(&self, caret: usize) -> usize {
        if !self.multiline {
            return 0;
        }
        self.content
            .get(..caret)
            .and_then(|before| before.rfind('\n'))
            .map_or(0, |newline| newline + 1)
    }

    /// Wrapped rows follow the first strong character of the caret's paragraph.
    fn rtl(&self) -> bool {
        let start = self.paragraph_start(self.cursor_offset());
        let paragraph = self.content.get(start..).unwrap_or_default();
        unicode_bidi::get_base_direction(paragraph) == unicode_bidi::Direction::Rtl
    }

    /// Move a character toward the end, or the start, or collapse a selection there.
    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let offset = match (self.selected_range.is_empty(), forward) {
            (true, true) => self.next_boundary(self.cursor_offset()),
            (true, false) => self.previous_boundary(self.cursor_offset()),
            (false, true) => self.selected_range.end,
            (false, false) => self.selected_range.start,
        };
        self.move_to(offset, cx);
    }

    fn boundary(&self, forward: bool) -> usize {
        if forward {
            self.next_boundary(self.cursor_offset())
        } else {
            self.previous_boundary(self.cursor_offset())
        }
    }

    fn word(&self, forward: bool) -> usize {
        if forward {
            next_word(&self.content, self.cursor_offset())
        } else {
            previous_word(&self.content, self.cursor_offset())
        }
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        self.step(self.rtl(), cx);
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        self.step(!self.rtl(), cx);
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.boundary(self.rtl()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.boundary(!self.rtl()), cx);
    }

    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.word(self.rtl()), cx);
    }

    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.word(!self.rtl()), cx);
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.word(self.rtl()), cx);
    }

    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.word(!self.rtl()), cx);
    }

    fn delete_word_left(&mut self, _: &DeleteWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.delete_to(
            |input, caret| previous_word(&input.content, caret),
            None,
            cx,
        );
    }

    fn delete_word_right(&mut self, _: &DeleteWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.delete_to(|input, caret| next_word(&input.content, caret), None, cx);
    }

    fn delete_to_start(&mut self, _: &DeleteToStart, _: &mut Window, cx: &mut Context<Self>) {
        self.delete_to(|input, _| input.row_start(), None, cx);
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

    fn text_start(&mut self, _: &TextStart, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn text_end(&mut self, _: &TextEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), cx);
    }

    fn select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.row_start(), cx);
    }

    fn select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.row_end(), cx);
    }

    /// The row's end on the left of right-to-left text, its start otherwise.
    fn row_left(&self) -> usize {
        if self.rtl() {
            self.row_end()
        } else {
            self.row_start()
        }
    }

    fn row_right(&self) -> usize {
        if self.rtl() {
            self.row_start()
        } else {
            self.row_end()
        }
    }

    fn line_left(&mut self, _: &LineLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.row_left(), cx);
    }

    fn line_right(&mut self, _: &LineRight, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.row_right(), cx);
    }

    fn select_line_left(&mut self, _: &SelectLineLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.row_left(), cx);
    }

    fn select_line_right(&mut self, _: &SelectLineRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.row_right(), cx);
    }

    /// Where Home goes: the start of the caret's row, which is the whole text when it is one line.
    fn row_start(&self) -> usize {
        if !self.multiline {
            return 0;
        }
        let caret = self.content.floor_char_boundary(self.cursor_offset());
        // The last paint may predate a line break the user just inserted.
        let line_start = self.paragraph_start(caret);
        self.rows.as_ref().map_or(line_start, |rows| {
            let wrapped_start = rows.row(rows.row_of(caret)).start;
            line_start.max(self.content.floor_char_boundary(wrapped_start))
        })
    }

    fn row_end(&self) -> usize {
        if !self.multiline {
            return self.content.len();
        }
        let caret = self.content.floor_char_boundary(self.cursor_offset());
        // The last paint may predate edits or a line break the user just inserted.
        let line_end = self
            .content
            .get(caret..)
            .and_then(|after_caret| after_caret.find('\n'))
            .map_or(self.content.len(), |offset| {
                let newline = caret + offset;
                if newline > caret && self.content.as_bytes().get(newline - 1) == Some(&b'\r') {
                    newline - 1
                } else {
                    newline
                }
            });
        self.rows.as_ref().map_or(line_end, |rows| {
            let row = rows.row(rows.row_of(caret));
            if row.wrapped {
                let wrapped_end = rows.row_end(&self.content, row);
                line_end.min(wrapped_end).max(caret)
            } else {
                line_end
            }
        })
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
        let goal = self.goal_x.unwrap_or_else(|| rows.x(rows.row(row), from));
        let target = match row.checked_add_signed(delta) {
            Some(target) if target < rows.count() => rows.index_at(&self.content, target, goal),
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
        self.delete_to(Self::previous_boundary, Some(window), cx);
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        self.delete_to(Self::next_boundary, Some(window), cx);
    }

    fn delete_to(
        &mut self,
        boundary: impl FnOnce(&Self, usize) -> usize,
        bell: Option<&Window>,
        cx: &mut Context<Self>,
    ) {
        let mut range = self.selected_range.clone();
        if range.is_empty() {
            let caret = range.start;
            let target = boundary(self, caret);
            if target == caret {
                if let Some(window) = bell {
                    window.play_system_bell();
                }
                return;
            }
            range = caret.min(target)..caret.max(target);
        }
        // Undo records the actual selection before we erase this range.
        self.edit(
            self.marked_range.clone().unwrap_or(range),
            "",
            Some(EditRun::Deleting),
            cx,
        );
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        // Dragging after a double or triple click keeps the word or text it selected.
        self.is_selecting = event.click_count == 1;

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

    fn on_drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        self.is_selecting &= event.dragging();
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        }
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let text = pasted(&text, self.multiline);
            self.edit_run = None;
            self.replace_text_in_range(None, &text, window, cx);
            self.edit_run = None;
        }
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = self.undo.pop() {
            if self.marked_range.is_some() {
                self.redo.clear();
            }
            let Some(current) = self.restore(state) else {
                return;
            };
            self.redo.push(current);
            cx.emit(InputEvent::Changed);
            cx.notify();
        }
    }

    fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked_range.is_some() {
            return;
        }
        if let Some(state) = self.redo.pop()
            && let Some(current) = self.restore(state)
        {
            self.undo.push(current);
            cx.emit(InputEvent::Changed);
            cx.notify();
        }
    }

    fn inverse_edit(&self, removed: Range<usize>, inserted: usize) -> Option<Edit> {
        Some(Edit {
            range: removed.start..removed.start + inserted,
            text: self.content.get(removed)?.to_owned(),
            selection: self.selected_range.clone(),
            reversed: self.selection_reversed,
        })
    }

    /// Show an earlier text and selection, returning the one it replaced.
    fn restore(&mut self, state: Edit) -> Option<Edit> {
        let current = self.inverse_edit(state.range.clone(), state.text.len())?;
        self.content = [
            self.content.get(..state.range.start)?,
            &state.text,
            self.content.get(state.range.end..)?,
        ]
        .concat()
        .into();
        self.selected_range = state.selection;
        self.selection_reversed = state.reversed;
        self.marked_range = None;
        self.edit_run = None;
        self.goal_x = None;
        self.follow_caret = true;
        Some(current)
    }

    fn remember(
        &mut self,
        removed: Range<usize>,
        inserted: usize,
        run: Option<EditRun>,
    ) -> Option<()> {
        let continuing = self.marked_range.is_some()
            || (run.is_some() && run == self.edit_run && self.selected_range.is_empty());
        if continuing && let Some(step) = self.undo.last_mut() {
            // Keep the original text only where this edit extends the run.
            // Typing or replacing a preedit usually changes just its end.
            if removed.start < step.range.start {
                step.text
                    .insert_str(0, self.content.get(removed.start..step.range.start)?);
                step.range.start = removed.start;
            }
            if removed.end > step.range.end {
                step.text
                    .push_str(self.content.get(step.range.end..removed.end)?);
                step.range.end = removed.end;
            }
            step.range.end = step.range.end - removed.len() + inserted;
            return Some(());
        }
        // Retyping the same text can leave a different selection for the next edit.
        if self
            .undo
            .last()
            .is_some_and(|state| state.leaves_text_unchanged(&self.content))
        {
            self.undo.pop();
        }
        self.undo.push(self.inverse_edit(removed, inserted)?);
        Some(())
    }

    fn finish_edit(&mut self, cx: &mut Context<Self>) {
        // Preedit is provisional. Canceling at the caret leaves history and suggestions
        // alone, but canceling over a selection can still delete the selected text.
        if self.marked_range.take().is_some()
            && self
                .undo
                .last()
                .is_some_and(|state| state.leaves_text_unchanged(&self.content))
        {
            self.undo.pop();
            self.edit_run = None;
        } else {
            self.redo.clear();
            cx.emit(InputEvent::Changed);
        }
        cx.notify();
    }

    fn display_text(&self, color: Hsla) -> (SharedString, Hsla) {
        if self.content.is_empty() {
            return (self.placeholder.clone(), self.placeholder_color);
        }
        // Preserve byte offsets. Only a multi-line field gives LF a visible break.
        let spaces: &[_] = if self.multiline {
            &['\r']
        } else {
            &['\n', '\r']
        };
        let text = if self.content.contains(spaces) {
            self.content.replace(spaces, " ").into()
        } else {
            self.content.clone()
        };
        (text, color)
    }

    fn on_scroll_wheel(
        &mut self,
        event: &ScrollEvent,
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
        self.scroll.y = (self.scroll.y - delta).clamp(px(0.), overflow);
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
        self.edit_run = None;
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
        let (Some(rows), Some(bounds)) = (&self.rows, self.last_bounds) else {
            return 0;
        };
        rows.index_for_point(&self.content, position - bounds.origin + self.scroll)
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.edit_run = None;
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

    fn edit_range(&self, range_utf16: Option<Range<usize>>) -> Range<usize> {
        range_utf16
            .map(|range| byte_range(&self.content, range, None))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone())
    }

    /// Replace a byte range and return the byte range occupied by the inserted text.
    fn replace(
        &mut self,
        range: Range<usize>,
        text: &str,
        run: Option<EditRun>,
        cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        if self.read_only || range.start > range.end {
            return None;
        }
        let before = self.content.get(..range.start)?;
        let after = self.content.get(range.end..)?;
        let mut content = String::with_capacity(before.len() + text.len() + after.len());
        content.push_str(before);
        if let Some(allowed) = self.allowed {
            content.extend(text.chars().filter(|&ch| allowed(ch)));
        } else {
            content.push_str(text);
        }
        let inserted = range.start..content.len();
        if inserted.is_empty() && !text.is_empty() {
            // Rejected input isn't a deletion. Roll back any provisional text, too.
            if self.marked_range.is_some()
                && let Some(previous) = self.undo.pop()
            {
                self.restore(previous);
                cx.notify();
            }
            return None;
        }
        content.push_str(after);
        self.remember(range, inserted.len(), run)?;
        self.content = content.into();
        self.edit_run = run;
        self.goal_x = None;
        self.follow_caret = true;
        self.selection_reversed = false;
        Some(inserted)
    }

    fn edit(
        &mut self,
        range: Range<usize>,
        text: &str,
        run: Option<EditRun>,
        cx: &mut Context<Self>,
    ) {
        let Some(inserted) = self.replace(range, text, run, cx) else {
            return;
        };
        self.selected_range = inserted.end..inserted.end;
        self.finish_edit(cx);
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
        GraphemeCursor::new(offset, self.content.len(), true)
            .prev_boundary(&self.content, 0)
            .ok()
            .flatten()
            .unwrap_or(offset)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        GraphemeCursor::new(offset, self.content.len(), true)
            .next_boundary(&self.content, 0)
            .ok()
            .flatten()
            .unwrap_or(offset)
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
        let range = byte_range(&self.content, range_utf16, None);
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

    /// Accept the composed text as typed, so owners hear about it like any other edit.
    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.marked_range.is_some() {
            self.finish_edit(cx);
        }
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let run = (range_utf16.is_none() && !new_text.is_empty()).then_some(EditRun::Typing);
        self.edit(self.edit_range(range_utf16), new_text, run, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // XIM cancels composition with an empty preedit. Any selection it
        // replaced is now gone, with no commit event to tell the field's owner.
        if new_text.is_empty() {
            if self.marked_range.is_some() || range_utf16.is_some() {
                self.edit(self.edit_range(range_utf16), "", None, cx);
            }
            return;
        }
        let Some(inserted) = self.replace(self.edit_range(range_utf16), new_text, None, cx) else {
            return;
        };
        // A Wayland input method can ask the field to hide its caret while
        // composing. Other platforms omit the selection to mean the end.
        #[cfg(target_os = "linux")]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            self.hide_marked_cursor = new_selected_range_utf16.is_none()
                && HasWindowHandle::window_handle(_window)
                    .is_ok_and(|handle| matches!(handle.as_raw(), RawWindowHandle::Wayland(_)));
        }
        self.selected_range = match new_selected_range_utf16 {
            Some(range) => {
                let relative = byte_range(new_text, range, self.allowed);
                inserted.start + relative.start..inserted.start + relative.end
            }
            None => inserted.end..inserted.end,
        };
        self.marked_range = Some(inserted);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = byte_range(&self.content, range_utf16, None);
        let rows = self.rows.as_ref()?;
        let index = rows.row_of(range.start);
        // An IME can ask before the newly marked text is painted. Both byte
        // offsets clamp to the row that was actually drawn.
        rows.bounds(bounds.origin - self.scroll, index, range, px(0.))
            .into_iter()
            .reduce(|all, span| all.union(&span))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let local = self.last_bounds?.localize(&point)? + self.scroll;
        if self.content.is_empty() {
            return Some(0);
        }
        let rows = self.rows.as_ref()?;
        if let Lines::Single(line) = &rows.text
            && local.x >= line.width
        {
            return None;
        }
        let index = rows.index_for_point(&self.content, local);
        Some(self.offset_to_utf16(index))
    }
}

struct TextElement {
    input: Entity<SearchInput>,
}

#[derive(PartialEq)]
enum FieldKind {
    Single,
    SearchHint,
    Multiline,
}

#[derive(PartialEq)]
struct FieldText {
    kind: FieldKind,
    text: SharedString,
    style: gpui::TextStyle,
    font_size: Pixels,
    scale: f32,
}

impl FieldText {
    fn new(input: &SearchInput, window: &Window) -> Self {
        let mut style = window.text_style();
        let (text, color) = input.display_text(style.color);
        style.color = color;
        let kind = if input.multiline {
            FieldKind::Multiline
        } else if input.content.is_empty() && text == SEARCH_HINT {
            FieldKind::SearchHint
        } else {
            FieldKind::Single
        };
        Self {
            kind,
            text,
            font_size: style.font_size.to_pixels(window.rem_size()),
            style,
            scale: window.scale_factor(),
        }
    }

    fn previous<'a>(
        &self,
        input: &'a SearchInput,
        line_height: Pixels,
    ) -> Option<(Pixels, &'a Rows)> {
        let rows = input.rows.as_ref()?;
        (rows.line_height == line_height && rows.source.as_deref() == Some(self))
            .then_some((input.last_bounds?.size.width, rows))
    }

    fn lines(&self, width: Pixels, window: &Window) -> impl Iterator<Item = WrappedLine> {
        let run = self.style.to_run(self.text.len());
        window
            .text_system()
            .shape_text(self.text.clone(), self.font_size, &[run], Some(width), None)
            .unwrap_or_default()
            .into_iter()
    }

    fn measure(&self, width: Pixels, window: &Window) -> usize {
        if let Some(ranges) = editor_rows(&self.text, &self.style, width, window) {
            return ranges.len();
        }
        self.lines(width, window)
            .map(|line| line.wrap_boundaries().len() + 1)
            .sum()
    }

    fn shape(self, width: Pixels, line_height: Pixels, window: &Window) -> Rows {
        let mut rows = if self.kind == FieldKind::Multiline {
            if let Some(ranges) = editor_rows(&self.text, &self.style, width, window) {
                let run = self.style.to_run(self.text.len());
                Rows::from_ranges(&self.text, ranges, self.font_size, run, window)
            } else {
                Rows::new(self.lines(width, window), line_height)
            }
        } else {
            let shape = |text: SharedString| {
                let run = TextRun {
                    len: text.len(),
                    font: self.style.font(),
                    color: self.style.color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                window
                    .text_system()
                    .shape_line(text, self.font_size, &[run], None)
            };
            let mut line = shape(self.text.clone());
            if self.kind == FieldKind::SearchHint && line.width > width {
                line = shape("Search".into());
            }
            Rows::single(line, line_height)
        };
        // A failed multiline layout falls back to an empty line. Retry it next frame.
        if self.kind != FieldKind::Multiline || matches!(rows.text, Lines::Wrapped { .. }) {
            rows.source = Some(Box::new(self));
        }
        rows
    }
}

struct PrepaintState {
    /// Scrolling and selection can reuse the rows on screen.
    rows: Option<Rows>,
    caret: Bounds<Pixels>,
    selection: Vec<PaintQuad>,
    scroll: Point<Pixels>,
}

struct Rows {
    text: Lines,
    source: Option<Box<FieldText>>,
    /// Each line's caret positions, in the order of its lines.
    carets: Vec<Carets>,
    line_height: Pixels,
}

// A single-line search field keeps GPUI's inline shaping and decoration storage.
#[expect(
    clippy::large_enum_variant,
    reason = "an input holds one shaped value; boxing a single line would allocate on every keystroke"
)]
enum Lines {
    Single(ShapedLine),
    Wrapped {
        lines: Vec<WrappedLine>,
        rows: Vec<Row>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Row {
    line: usize,
    line_start: usize,
    start: usize,
    end: usize,
    start_x: Pixels,
    wrapped: bool,
}

impl Rows {
    fn single(line: ShapedLine, line_height: Pixels) -> Self {
        Self {
            carets: vec![Carets::new(&line, &line.text, 0)],
            text: Lines::Single(line),
            source: None,
            line_height,
        }
    }

    /// Shape logical rows separately. Asking GPUI to wrap a right-to-left
    /// paragraph gives breaks in visual order, which can run backwards.
    fn from_ranges(
        text: &str,
        ranges: Vec<Range<usize>>,
        font_size: Pixels,
        mut run: TextRun,
        window: &Window,
    ) -> Self {
        let mut lines = Vec::with_capacity(ranges.len());
        let mut rows = Vec::with_capacity(ranges.len());
        let mut carets = Vec::with_capacity(ranges.len());
        let mut directions = text
            .split('\n')
            .map(|p| unicode_bidi::get_base_direction(p) == unicode_bidi::Direction::Rtl);
        let mut rtl = directions.next().unwrap_or_default();
        for range in ranges {
            let content = text.get(range.clone()).unwrap_or_default();
            let mark = if content.is_empty() {
                ""
            } else {
                direction_mark(content, rtl)
            };
            let line_text = if mark.is_empty() {
                SharedString::new(content)
            } else {
                format!("{mark}{content}").into()
            };
            run.len = line_text.len();
            let Some(line) = window
                .text_system()
                .shape_text(line_text, font_size, std::slice::from_ref(&run), None, None)
                .ok()
                .and_then(|mut lines| lines.pop())
            else {
                return Self::single(ShapedLine::default(), window.line_height());
            };
            let wrapped = text
                .as_bytes()
                .get(range.end)
                .is_some_and(|&byte| byte != b'\n');
            if !wrapped {
                rtl = directions.next().unwrap_or_default();
            }
            carets.push(Carets::new(&line.unwrapped_layout, &line.text, mark.len()));
            rows.push(Row {
                line: lines.len(),
                line_start: range.start,
                start: range.start,
                end: range.end,
                start_x: px(0.),
                wrapped,
            });
            lines.push(line);
        }
        Self {
            text: Lines::Wrapped { lines, rows },
            source: None,
            carets,
            line_height: window.line_height(),
        }
    }

    fn new(lines: impl IntoIterator<Item = WrappedLine>, line_height: Pixels) -> Self {
        let lines: Vec<_> = lines.into_iter().collect();
        if lines.is_empty() {
            return Self::single(ShapedLine::default(), line_height);
        }
        let mut rows = Vec::new();
        let mut offset = 0;
        for (index, line) in lines.iter().enumerate() {
            let layout = &line.unwrapped_layout;
            let breaks = line
                .wrap_boundaries()
                .iter()
                .map(|boundary| &layout.runs[boundary.run_ix].glyphs[boundary.glyph_ix]);
            let mut start = 0;
            let mut start_x = layout.x_for_index(0);
            for end in breaks.map(Some).chain([None]) {
                let stop = end.map_or(line.len(), |glyph| glyph.index);
                rows.push(Row {
                    line: index,
                    line_start: offset,
                    start: offset + start,
                    end: offset + stop,
                    start_x,
                    wrapped: end.is_some(),
                });
                if let Some(glyph) = end {
                    start = glyph.index;
                    start_x = glyph.position.x;
                }
            }
            offset += line.len() + 1;
        }
        Self {
            carets: lines
                .iter()
                .map(|line| Carets::new(&line.unwrapped_layout, &line.text, 0))
                .collect(),
            text: Lines::Wrapped { lines, rows },
            source: None,
            line_height,
        }
    }

    fn count(&self) -> usize {
        match &self.text {
            Lines::Single(_) => 1,
            Lines::Wrapped { rows, .. } => rows.len(),
        }
    }

    fn row(&self, index: usize) -> Row {
        match &self.text {
            Lines::Single(line) => Row {
                line: 0,
                line_start: 0,
                start: 0,
                end: line.len,
                start_x: px(0.),
                wrapped: false,
            },
            Lines::Wrapped { rows, .. } => rows[index],
        }
    }

    /// The row showing a caret at this offset. At a wrap it belongs to the next row.
    fn row_of(&self, index: usize) -> usize {
        match &self.text {
            Lines::Single(_) => 0,
            Lines::Wrapped { rows, .. } => {
                rows.iter().rposition(|row| row.start <= index).unwrap_or(0)
            }
        }
    }

    fn x(&self, row: Row, index: usize) -> Pixels {
        self.carets[row.line].x(index.clamp(row.start, row.end) - row.line_start) - row.start_x
    }

    /// The boxes that cover a range on one row, left to right. Text that changes
    /// direction can split a range into several. An empty range is a caret's line,
    /// as wide as the padding.
    fn bounds(
        &self,
        origin: Point<Pixels>,
        index: usize,
        range: Range<usize>,
        padding: Pixels,
    ) -> Vec<Bounds<Pixels>> {
        let row = self.row(index);
        let top = origin.y + self.line_height * index as f32;
        let start = range.start.clamp(row.start, row.end) - row.line_start;
        let end = range.end.clamp(row.start, row.end) - row.line_start;
        let mut spans = self.carets[row.line].spans(start..end.max(start));
        if let Some((_, right)) = spans.last_mut() {
            *right += padding;
        }
        let left = origin.x - row.start_x;
        spans
            .into_iter()
            .map(|(start, end)| {
                Bounds::from_corners(
                    point(left + start, top),
                    point(left + end, top + self.line_height),
                )
            })
            .collect()
    }

    /// The last caret offset on this row, before a wrap or a line break.
    fn row_end(&self, content: &str, row: Row) -> usize {
        let start = content.floor_char_boundary(row.start);
        let end = content.floor_char_boundary(row.end);
        if row.wrapped {
            content
                .get(start..end)
                .and_then(|line| line.grapheme_indices(true).next_back())
                .map_or(start, |(index, _)| start + index)
        } else if content
            .as_bytes()
            .get(..=end)
            .is_some_and(|prefix| prefix.ends_with(b"\r\n"))
        {
            (end - 1).max(start)
        } else {
            end
        }
    }

    fn index_at(&self, content: &str, index: usize, x: Pixels) -> usize {
        let row = self.row(index);
        let end = self.row_end(content, row);
        if end <= row.start {
            return end;
        }
        let stops = row.start - row.line_start..=end - row.line_start;
        let offset = row.line_start + self.carets[row.line].closest(row.start_x + x, stops);
        content.floor_char_boundary(offset)
    }

    fn index_for_point(&self, content: &str, position: Point<Pixels>) -> usize {
        let index = ((position.y / self.line_height).max(0.) as usize).min(self.count() - 1);
        self.index_at(content, index, position.x)
    }

    fn height(&self) -> Pixels {
        self.line_height * self.count() as f32
    }

    // Text runs can miss a marked word when glyphs are drawn out of byte order.
    // Use the same spans as a selection, including across direction changes.
    fn underline(&self, origin: Point<Pixels>, range: Range<usize>, window: &mut Window) {
        let style = UnderlineStyle {
            color: Some(window.text_style().color),
            thickness: px(1.),
            wavy: false,
        };
        for index in self.row_of(range.start)..=self.row_of(range.end) {
            let row = self.row(index);
            let layout: &LineLayout = match &self.text {
                Lines::Single(line) => line,
                Lines::Wrapped { lines, .. } => &lines[row.line].unwrapped_layout,
            };
            let y = gpui::underline_y_offset(window.line_height(), layout.ascent, layout.descent)
                .min(self.line_height - style.thickness);
            for span in self.bounds(origin, index, range.clone(), px(0.)) {
                if span.size.width > px(0.) {
                    window.paint_underline(
                        point(span.left(), span.top() + y),
                        span.size.width,
                        &style,
                    );
                }
            }
        }
    }

    fn paint(&self, origin: Point<Pixels>, window: &mut Window, cx: &mut App) {
        let height = window.line_height();
        let align = gpui::TextAlign::Left;
        match &self.text {
            Lines::Single(line) => {
                if let Err(error) = line.paint(origin, height, align, None, window, cx) {
                    eprintln!("Could not draw the search text: {error:#}");
                }
            }
            Lines::Wrapped { lines, .. } => {
                let mut origin = origin;
                let clip = window.content_mask().bounds;
                for line in lines {
                    // Leave room for tall glyphs just above or below the field.
                    if origin.y > clip.bottom() + height {
                        break;
                    }
                    let bottom = origin.y + height * (line.wrap_boundaries().len() + 1) as f32;
                    if bottom >= clip.top() - height
                        && let Err(error) = line.paint(origin, height, align, None, window, cx)
                    {
                        eprintln!("Could not draw the text: {error:#}");
                    }
                    origin.y = bottom;
                }
            }
        }
    }
}

/// Caret and selection positions in a shaped line. Text offsets go forward
/// in reading order, while x coordinates go forward from the left.
#[derive(Debug)]
struct Carets {
    /// Grapheme clusters in text order.
    clusters: Vec<Cluster>,
    /// The line reads right to left, as its first strong character does. Chrome
    /// gives the web's search box this direction with `dir="auto"`.
    rtl: bool,
    width: Pixels,
    len: usize,
}

#[derive(Debug)]
struct Cluster {
    range: Range<usize>,
    left: Pixels,
    right: Pixels,
    rtl: bool,
}

impl Cluster {
    /// The edge the caret sits on just before this cluster.
    fn leading(&self) -> Pixels {
        if self.rtl { self.right } else { self.left }
    }

    /// The edge the caret sits on just after this cluster.
    fn trailing(&self) -> Pixels {
        if self.rtl { self.left } else { self.right }
    }
}

impl Carets {
    fn new(layout: &LineLayout, text: &str, prefix: usize) -> Self {
        let rtl = unicode_bidi::get_base_direction(text) == unicode_bidi::Direction::Rtl;
        // Direction marks added for display never become caret stops.
        let text = text.get(prefix..).unwrap_or_default();
        let len = layout.len - prefix;
        let starts: Vec<usize> = text
            .grapheme_indices(true)
            .map(|(start, _)| start)
            .collect();
        let grapheme = |index: usize| {
            let next = starts.partition_point(|&start| start <= index);
            next.checked_sub(1).map_or(index, |i| starts[i])
        };
        let mut clusters: Vec<Cluster> = Vec::new();
        for glyph in layout.runs.iter().flat_map(|run| &run.glyphs) {
            let Some(offset) = glyph.index.checked_sub(prefix) else {
                continue;
            };
            let start = grapheme(offset);
            clusters.push(Cluster {
                range: start..start,
                left: glyph.position.x,
                right: layout.width,
                rtl: false,
            });
        }
        // A shaper may emit glyphs in either order. Neighbors in the source
        // define a cluster's byte range, neighbors on screen define its width.
        clusters.sort_by_key(|cluster| (cluster.range.start, cluster.left));
        clusters.dedup_by_key(|cluster| cluster.range.start);
        for i in 0..clusters.len() {
            clusters[i].range.end = clusters.get(i + 1).map_or(len, |next| next.range.start);
        }
        let mut visual: Vec<_> = (0..clusters.len()).collect();
        visual.sort_by_key(|&i| clusters[i].left);
        for (slot, &i) in visual.iter().enumerate() {
            let left = slot.checked_sub(1).map(|prev| &clusters[visual[prev]]);
            let right = visual.get(slot + 1).map(|&next| &clusters[next]);
            let here = &clusters[i].range;
            let width_end = right.map_or(layout.width, |next| next.left);
            let reversed = if left.is_some_and(|c| c.range.start == here.end)
                || right.is_some_and(|c| c.range.end == here.start)
            {
                true
            } else if left.is_some_and(|c| c.range.end == here.start)
                || right.is_some_and(|c| c.range.start == here.end)
            {
                false
            } else {
                // A lone letter reads in its own direction, a lone space in the line's.
                match text
                    .get(here.clone())
                    .and_then(|s| s.chars().next())
                    .map(unicode_bidi::bidi_class)
                {
                    Some(unicode_bidi::BidiClass::R | unicode_bidi::BidiClass::AL) => true,
                    Some(unicode_bidi::BidiClass::L) => false,
                    _ => rtl,
                }
            };
            clusters[i].right = width_end;
            clusters[i].rtl = reversed;
        }
        Self {
            clusters,
            rtl,
            width: layout.width,
            len,
        }
    }

    /// The caret's x before the character at this offset. Between runs of different
    /// directions, it stays with the run that reads the line's way, as Chrome's does.
    fn x(&self, index: usize) -> Pixels {
        let next = self.clusters.partition_point(|c| c.range.start < index);
        self.x_with_next_cluster(index, next)
    }

    fn x_with_next_cluster(&self, index: usize, next: usize) -> Pixels {
        if index >= self.len {
            return if self.rtl { px(0.) } else { self.width };
        }
        let after = self
            .clusters
            .get(next)
            .filter(|cluster| cluster.range.start == index);
        let before = next.checked_sub(1).map(|before| &self.clusters[before]);
        match (before, after) {
            (Some(before), _) if before.range.end > index => before.leading(),
            (Some(before), Some(after)) if before.rtl != self.rtl && after.rtl == self.rtl => {
                after.leading()
            }
            (Some(before), _) => before.trailing(),
            (None, Some(after)) => after.leading(),
            (None, None) if self.rtl => self.width,
            (None, None) => px(0.),
        }
    }

    /// The caret offset within these bounds whose caret is nearest to x.
    fn closest(&self, x: Pixels, stops: RangeInclusive<usize>) -> usize {
        let (start, end) = stops.into_inner();
        let first = self.clusters.partition_point(|c| c.range.start < start);
        self.clusters
            .iter()
            .enumerate()
            .skip(first)
            .take_while(|(_, c)| c.range.start <= end)
            .map(|(slot, c)| (c.range.start, self.x_with_next_cluster(c.range.start, slot)))
            .chain([(start, self.x(start)), (end, self.x(end))])
            .min_by_key(|(_, at)| (*at - x).abs())
            .map_or(start, |(index, _)| index)
    }

    /// The horizontal stretches a range covers, left to right. A range that
    /// crosses a change of direction can be split on screen.
    fn spans(&self, range: Range<usize>) -> Vec<(Pixels, Pixels)> {
        if range.is_empty() {
            let x = self.x(range.start);
            return vec![(x, x)];
        }
        let first = self
            .clusters
            .partition_point(|cluster| cluster.range.end <= range.start);
        let mut boxes: Vec<_> = self.clusters[first..]
            .iter()
            .take_while(|cluster| cluster.range.start < range.end)
            .map(|cluster| (cluster.left, cluster.right))
            .collect();
        boxes.sort();
        let mut spans: Vec<(Pixels, Pixels)> = Vec::new();
        for (left, right) in boxes {
            match spans.last_mut() {
                Some(last) if left <= last.1 + px(0.5) => last.1 = last.1.max(right),
                _ => spans.push((left, right)),
            }
        }
        spans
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
        let wrap = FieldText::new(input, window);
        let line_height = window.line_height();
        let previous = wrap
            .previous(input, line_height)
            .map(|(width, rows)| (width, rows.count()));
        let layout = window.request_measured_layout(style, move |known, available, window, _| {
            let width = known.width.or(match available.width {
                AvailableSpace::Definite(width) => Some(width),
                _ => None,
            });
            let count = match width {
                None => wrap.text.split('\n').take(MAX_ROWS).count(),
                Some(width) => previous
                    .filter(|(old, _)| *old == width)
                    .map_or_else(|| wrap.measure(width, window), |(_, count)| count),
            };
            size(
                width.unwrap_or_default(),
                line_height * count.clamp(1, MAX_ROWS) as f32,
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
        let selected_range = input.selected_range.clone();
        let cursor = input.cursor_offset();
        let mut changed = None;
        let text = FieldText::new(input, window);
        let width = bounds.size.width;
        let line_height = if input.multiline {
            window.line_height()
        } else {
            bounds.size.height
        };
        let rows: &Rows = match text.previous(input, line_height) {
            Some((old_width, rows)) if old_width == width => rows,
            _ => changed.insert(text.shape(width, line_height, window)),
        };
        let caret_row = rows.row_of(cursor);
        let caret_top = rows.line_height * caret_row as f32;
        let caret_x = rows.x(rows.row(caret_row), cursor);
        let scroll = if input.multiline {
            let mut y = input.scroll.y;
            if input.follow_caret {
                y = y
                    .max(caret_top + rows.line_height - bounds.size.height)
                    .min(caret_top);
            }
            point(
                px(0.),
                y.clamp(px(0.), (rows.height() - bounds.size.height).max(px(0.))),
            )
        } else {
            point(
                single_line_scroll(
                    input.scroll.x,
                    caret_x,
                    rows.carets[0].width,
                    bounds.size.width,
                ),
                px(0.),
            )
        };
        let origin = bounds.origin - scroll;
        let selection = if selected_range.is_empty() {
            Vec::new()
        } else {
            let first = (scroll.y / rows.line_height) as usize;
            let end = ((scroll.y + bounds.size.height) / rows.line_height).ceil() as usize;
            (first..end.min(rows.count()))
                .flat_map(|index| {
                    let row = rows.row(index);
                    if selected_range.start > row.end || selected_range.end <= row.start {
                        return Vec::new();
                    }
                    // A selected line break shows as a sliver past the end of the row.
                    let padding = if input.multiline && selected_range.end > row.end && !row.wrapped
                    {
                        px(6.)
                    } else {
                        px(0.)
                    };
                    rows.bounds(origin, index, selected_range.clone(), padding)
                })
                .map(|span| fill(span, input.theme.text_selection))
                .collect()
        };
        PrepaintState {
            caret: Bounds::new(
                origin + point(caret_x, caret_top),
                size(px(2.), rows.line_height),
            ),
            rows: changed,
            selection,
            scroll,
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
        let origin = bounds.origin - prepaint.scroll;
        let focused = focus_handle.is_focused(window);
        self.input.update(cx, |input, cx| {
            if let Some(rows) = prepaint.rows.take() {
                input.rows = Some(rows);
            }
            if let Some(rows) = &input.rows {
                rows.paint(origin, window, cx);
                if let Some(marked) = input.marked_range.clone() {
                    rows.underline(origin, marked, window);
                }
            }
            input.last_bounds = Some(bounds);
            input.scroll = prepaint.scroll;
            input.follow_caret = false;

            // Let the input method anchor candidates to the active selection end.
            // While composing, the platform positions them at the marked text.
            let caret = (focused && input.marked_range.is_none()).then_some(prepaint.caret);
            if input.ime_caret != caret {
                input.ime_caret = caret;
                if caret.is_some() {
                    window.invalidate_character_coordinates();
                }
            }
            if focused
                && input.selected_range.is_empty()
                && !(input.hide_marked_cursor && input.marked_range.is_some())
            {
                window.paint_quad(fill(prepaint.caret, input.color));
            }
        });
        // A drag goes on selecting outside the field, where the field itself hears no moves.
        let input = self.input.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture && input.read(cx).is_selecting {
                input.update(cx, |input, cx| input.on_drag(event, cx));
            }
        });
    }
}

impl Render for SearchInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Releasing a key in another field or workspace sends no KeyUp here.
        if !self.focus_handle.is_focused(window) {
            self.edit_run = None;
        }
        self.activation.get_or_insert_with(|| {
            cx.observe_window_activation(window, |input, _, _| input.edit_run = None)
        });
        div()
            .id("text-field")
            .role(if self.multiline {
                Role::MultilineTextInput
            } else {
                Role::TextInput
            })
            .aria_label(self.placeholder.clone())
            .when(window.is_a11y_active(), |field| {
                field.aria_value(self.content.clone())
            })
            .flex()
            .key_context(if self.multiline {
                "SearchInput multiline"
            } else {
                "SearchInput"
            })
            .track_focus(&self.focus_handle(cx))
            .cursor(CursorStyle::IBeam)
            .on_key_up(cx.listener(|input, _, _, _| {
                if input.edit_run == Some(EditRun::Deleting) {
                    input.edit_run = None;
                }
            }))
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
            .on_action(cx.listener(Self::text_start))
            .on_action(cx.listener(Self::text_end))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::line_left))
            .on_action(cx.listener(Self::line_right))
            .on_action(cx.listener(Self::select_line_left))
            .on_action(cx.listener(Self::select_line_right))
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
                field.on_scroll(cx.listener(Self::on_scroll_wheel))
            })
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::blur))
            .w_full()
            .overflow_hidden()
            .text_color(self.color)
            .line_height(self.line_height)
            .text_size(self.text_size)
            .child(
                div()
                    .w_full()
                    .when(!self.multiline, |text| text.h(self.line_height))
                    .child(TextElement { input: cx.entity() }),
            )
    }
}

impl Focusable for SearchInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// How far a single-line field scrolls its text left to keep the caret in view. As in a
/// browser, it never scrolls past the end of the text, so deleting at the end or
/// widening the field brings back text instead of leaving blank space after it.
fn single_line_scroll(previous: Pixels, caret: Pixels, text: Pixels, field: Pixels) -> Pixels {
    // Leave room for the 2 px caret at the end.
    let width = (field - px(2.)).max(px(0.));
    previous
        .max(caret - width)
        .min(caret)
        .min(text - width)
        .max(px(0.))
}

/// Clipboard text as a field accepts it. A Windows line break, CR LF, is one break, so a
/// single-line field turns it into one space rather than two.
fn pasted(text: &str, multiline: bool) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    if multiline {
        text.replace('\t', " ")
    } else {
        text.replace(['\n', '\t'], " ")
    }
}

/// Count UTF-16 units in the platform text and bytes in the text the field accepts.
/// Offsets inside a surrogate pair round up to the next scalar boundary.
fn byte_range(text: &str, utf16: Range<usize>, allowed: Option<fn(char) -> bool>) -> Range<usize> {
    let byte_offset = |offset| {
        let mut units = 0;
        let mut bytes = 0;
        for ch in text.chars() {
            if units >= offset {
                break;
            }
            units += ch.len_utf16();
            if allowed.is_none_or(|accept| accept(ch)) {
                bytes += ch.len_utf8();
            }
        }
        bytes
    };
    byte_offset(utf16.start)..byte_offset(utf16.end)
}

/// The words of a text. An emoji or a symbol such as ♫ counts as one, while spaces and
/// punctuation only separate them.
fn words(text: &str) -> impl DoubleEndedIterator<Item = (usize, &str)> {
    text.split_word_bound_indices().filter(|(_, word)| {
        word.contains(|ch: char| {
            ch.is_alphanumeric()
                || matches!(ch, '\u{2190}'..='\u{2bff}' | '\u{1f000}'..='\u{1faff}')
        })
    })
}

fn previous_word(text: &str, offset: usize) -> usize {
    words(text)
        .rev()
        .find_map(|(start, _)| (start < offset).then_some(start))
        .unwrap_or(0)
}

fn next_word(text: &str, offset: usize) -> usize {
    words(text)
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

        // A selection made toward the start leaves the caret there; the composition that
        // replaces it reports its own segment as a forward selection.
        input.select_all_text(cx);
        input.replace_and_mark_text_in_range(None, "東京", Some(0..1), window, cx);
        let selection = input.selected_text_range(false, window, cx);
        assert_eq!(
            selection.map(|selection| (selection.range, selection.reversed)),
            Some((0..1, false))
        );
    });
    cx.new(SearchInput::new).update(cx, |input, cx| {
        // An IME can reconvert a whole word after marking only its middle.
        input.set_value("one 東京湾 end".into(), cx);
        input.replace_and_mark_text_in_range(Some(5..6), "きょう", Some(0..3), window, cx);
        assert_eq!(input.value(), "one 東きょう湾 end");
        input.replace_text_in_range(Some(4..9), "とうきょうわん", window, cx);
        assert_eq!(input.value(), "one とうきょうわん end");
        input.undo(&Undo, window, cx);
        assert_eq!(input.value(), "one 東京湾 end");
        input.redo(&Redo, window, cx);
        assert_eq!(input.value(), "one とうきょうわん end");
    });
    cx.new(SearchInput::new).update(cx, |input, cx| {
        input.set_allowed(|ch| ch.is_ascii_digit() || ch == ':');
        input.set_value("2:15".into(), cx);
        input.select_all_text(cx);
        input.replace_text_in_range(None, "x", window, cx);
        assert_eq!(input.selected_text(), Some("2:15"));

        input.replace_and_mark_text_in_range(None, "し123", Some(1..2), window, cx);
        assert_eq!(input.value(), "123");
        assert_eq!(input.selected_text(), Some("1"));
        input.replace_text_in_range(None, "白", window, cx);
        assert_eq!(input.selected_text(), Some("2:15"));
        assert_eq!(input.marked_text_range(window, cx), None);
        input.replace_text_in_range(None, "", window, cx);
        assert_eq!(input.value(), "", "an explicit deletion still applies");
    });
    cx.new(SearchInput::new).update(cx, |input, cx| {
        input.set_read_only();
        input.set_value("https://music.youtube.com/watch?v=x".into(), cx);
        input.replace_text_in_range(None, "typed", window, cx);
        input.replace_and_mark_text_in_range(None, "東", None, window, cx);
        assert_eq!(input.value(), "https://music.youtube.com/watch?v=x");
        assert_eq!(input.marked_text_range(window, cx), None);
        assert!(
            input.undo.is_empty(),
            "A read-only field has nothing to undo after a key that changed nothing"
        );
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
        (0..rows.count())
            .map(|index| {
                let row = rows.row(index);
                (row.start..row.end, row.wrapped)
            })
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

        // A paste and Down can arrive before the shorter text has been painted.
        input.select_all_text(cx);
        input.replace_text_in_range(None, "one two three é", window, cx);
        input.down(&Down, window, cx);
        assert_eq!(input.cursor_offset(), "one two three é".len());

        input.set_value(TEXT.into(), cx);
        input.newline(&Newline, window, cx);
        input.delete_to_start(&DeleteToStart, window, cx);
        assert_eq!(input.value(), format!("{TEXT}\n"));

        let field = Bounds::new(point(px(8.), px(12.)), size(width, px(72.)));
        let caret = TEXT.len();
        let painted_end = input.bounds_for_range(caret..caret, field, window, cx);
        input.replace_and_mark_text_in_range(None, "東京", None, window, cx);
        let range = caret + 1..caret + 3;
        assert_eq!(input.marked_text_range(window, cx), Some(range.clone()));
        assert!(painted_end.is_some());
        assert_eq!(
            input.bounds_for_range(range, field, window, cx),
            painted_end,
            "An IME query before repaint must use the old row's endpoint"
        );

        input.set_value("Title\nאבגד".into(), cx);
        input.select_right(&SelectRight, window, cx);
        assert_eq!(input.selected_text(), Some("ד"));
        input.move_to("Title\n".len(), cx);
        input.select_left(&SelectLeft, window, cx);
        input.replace_text_in_range(None, "x", window, cx);
        assert_eq!(
            input.value(),
            "Title\nxבגד",
            "Shift+Left selected the line break"
        );
    });
}

#[cfg(test)]
mod tests {
    use super::{next_word, pasted, previous_word, single_line_scroll, word_at};
    use gpui::px;

    #[test]
    fn a_single_line_field_never_scrolls_past_the_end_of_its_text() {
        // 300 px of text in a 102 px field, scrolled to show the caret at its end.
        let end = single_line_scroll(px(0.), px(300.), px(300.), px(102.));
        assert_eq!(end, px(200.));
        assert_eq!(
            single_line_scroll(end, px(290.), px(290.), px(102.)),
            px(190.),
            "Backspace at the end keeps the field full instead of leaving a gap after the text"
        );
        assert_eq!(
            single_line_scroll(end, px(300.), px(300.), px(202.)),
            px(100.),
            "A wider field shows more of the start"
        );
        assert_eq!(
            single_line_scroll(end, px(150.), px(300.), px(102.)),
            px(150.),
            "Moving left within the text scrolls only once the caret reaches the edge"
        );
        assert_eq!(single_line_scroll(end, px(250.), px(300.), px(102.)), end);
        assert_eq!(
            single_line_scroll(px(40.), px(30.), px(50.), px(102.)),
            px(0.),
            "Text that fits never scrolls"
        );
    }

    #[test]
    fn pasting_a_windows_line_break_inserts_one_space_or_one_newline() {
        assert_eq!(
            pasted("one\r\ntwo\rthree\nfour\tfive", false),
            "one two three four five"
        );
        assert_eq!(
            pasted("one\r\ntwo\rthree\tfour", true),
            "one\ntwo\nthree four"
        );
    }

    #[test]
    fn enter_starts_a_line_only_in_a_multi_line_field() {
        use gpui::{KeyContext, Keymap, Keystroke};

        let keymap = Keymap::new(super::bindings());
        let page = KeyContext::parse("Music").unwrap();
        let single = [page.clone(), KeyContext::parse("SearchInput").unwrap()];
        let multi = [page, KeyContext::parse("SearchInput multiline").unwrap()];
        let action = |keys: &'static str, context: &[KeyContext]| {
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
            (secondary!("enter"), "Submit"),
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
    fn editing_keys_with_shift_or_insert_edit_text() {
        use gpui::{KeyContext, Keymap, Keystroke};

        let keymap = Keymap::new(super::bindings());
        let field = [KeyContext::parse("SearchInput").unwrap()];
        let action = |keys: &'static str| {
            let keystroke = Keystroke::parse(keys).unwrap();
            let (bindings, _) = keymap.bindings_for_input(&[keystroke], &field);
            bindings.first().map(|binding| binding.action().name())
        };
        assert_eq!(action("shift-backspace"), Some("text_input::Backspace"));
        if !cfg!(target_os = "macos") {
            assert_eq!(action("shift-insert"), Some("text_input::Paste"));
            assert_eq!(action("ctrl-insert"), Some("text_input::Copy"));
            assert_eq!(action("shift-delete"), Some("text_input::Cut"));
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

        let text = "road trip 🎵👩‍👩‍👧 ♫";
        let family = "road trip 🎵".len();
        assert_eq!(previous_word(text, text.len()), text.len() - "♫".len());
        assert_eq!(previous_word(text, text.len() - "♫".len()), family);
        assert_eq!(previous_word(text, family), "road trip ".len());
        assert_eq!(next_word(text, "road trip".len()), family);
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

    /// Ten-pixel glyphs in their screen positions, returned in text order as
    /// GPUI can do for a right-to-left line on Linux.
    fn shaped(text: &str, screen_order: &[usize]) -> super::Carets {
        shaped_after_mark("", text, screen_order)
    }

    /// The same, for a line drawn after a direction mark that the text doesn't contain.
    fn shaped_after_mark(mark: &str, text: &str, screen_order: &[usize]) -> super::Carets {
        use gpui::{FontId, GlyphId, LineLayout, ShapedGlyph, ShapedRun, point, px};
        let mut glyphs: Vec<_> = screen_order
            .iter()
            .enumerate()
            .map(|(slot, &index)| ShapedGlyph {
                id: GlyphId(0),
                position: point(px(10. * slot as f32), px(0.)),
                index: mark.len() + index,
                is_emoji: false,
            })
            .collect();
        glyphs.sort_by_key(|glyph| glyph.index);
        let layout = LineLayout {
            width: px(10. * screen_order.len() as f32),
            runs: vec![ShapedRun {
                font_id: FontId(0),
                glyphs,
            }],
            len: mark.len() + text.len(),
            ..Default::default()
        };
        super::Carets::new(&layout, &format!("{mark}{text}"), mark.len())
    }

    #[test]
    fn caret_in_right_to_left_text_moves_from_the_right_edge_leftward() {
        use gpui::px;
        // "שלום", drawn ם ו ל ש from the left.
        let carets = shaped("שלום", &[6, 4, 2, 0]);
        let xs: Vec<_> = [0, 2, 4, 6, 8].map(|index| carets.x(index)).into();
        assert_eq!(xs, [40., 30., 20., 10., 0.].map(px));
        assert_eq!(
            [1., 14., 24., 39.].map(|x| carets.closest(px(x), 0..=8)),
            [8, 6, 4, 0],
            "A click lands on the nearest edge between letters"
        );
        assert_eq!(
            [1., 20., 39.].map(|x| carets.closest(px(x), 2..=6)),
            [6, 4, 2],
            "Dragging beyond a wrapped row stops at its own edges"
        );
        assert_eq!(carets.spans(2..6), [(px(10.), px(30.))]);
    }

    #[test]
    fn caret_between_directions_stays_with_the_line_direction() {
        use gpui::px;
        // "ab אב" reads left to right: a b space, then ב א from the left.
        let carets = shaped("ab אב", &[0, 1, 2, 5, 3]);
        let xs: Vec<_> = [0, 1, 2, 3, 5, 7].map(|index| carets.x(index)).into();
        assert_eq!(
            xs,
            [0., 10., 20., 30., 40., 50.].map(px),
            "Chrome puts the caret before א after the space and the end at the line's end"
        );
        assert_eq!(
            carets.spans(1..4),
            [(px(10.), px(30.)), (px(40.), px(50.))],
            "Selecting b, the space and א paints two boxes"
        );

        // "אב cd" reads right to left: c d, then the space, then ב א.
        let carets = shaped("אב cd", &[5, 6, 4, 2, 0]);
        assert_eq!(carets.x(0), px(50.), "The start is on the right");
        assert_eq!(carets.x(7), px(0.), "The end is on the left");
        assert_eq!(carets.x(6), px(10.), "Latin letters keep their own order");

        // "ab אב cd" in a right-to-left paragraph: c d, the space, ב א, the space, a b.
        let carets = shaped_after_mark("\u{200F}", "ab אב cd", &[8, 9, 7, 5, 3, 2, 0, 1]);
        assert_eq!(carets.x(10), px(0.), "The mark doesn't hide the line's end");
    }

    #[test]
    fn caret_beside_a_letter_drawn_with_two_glyphs_clears_both() {
        use gpui::px;
        // "שׁל": ל, then the dot of שׁ, then its letter.
        let carets = shaped("שׁל", &[4, 2, 0]);
        assert_eq!(
            [0, 4, 6].map(|index| carets.x(index)),
            [30., 10., 0.].map(px)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_option_and_command_keys_edit_text_and_leave_back_to_the_page() {
        use gpui::{KeyContext, Keymap, Keystroke};

        let keymap = Keymap::new(super::bindings());
        let page = [KeyContext::parse("Music").unwrap()];
        let field = [page[0].clone(), KeyContext::parse("SearchInput").unwrap()];
        let action = |keys: &'static str, context: &[KeyContext]| {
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
            ("cmd-left", "LineLeft"),
            ("cmd-right", "LineRight"),
            ("cmd-shift-left", "SelectLineLeft"),
            ("cmd-shift-right", "SelectLineRight"),
            ("cmd-backspace", "DeleteToStart"),
            ("cmd-up", "TextStart"),
            ("cmd-down", "TextEnd"),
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

    #[test]
    fn row_end_clamps_stale_rows_to_utf8_boundaries() {
        let rows = super::Rows {
            text: super::Lines::Single(gpui::ShapedLine::default()),
            source: None,
            carets: Vec::new(),
            line_height: gpui::px(20.),
        };
        let stale_wrapped = super::Row {
            line: 0,
            line_start: 0,
            start: 10,
            end: 20,
            start_x: gpui::px(0.),
            wrapped: true,
        };
        // Content shrank below stale row.start / row.end and ends on a multibyte char.
        let content = "aé";
        let end = rows.row_end(content, stale_wrapped);
        assert!(content.is_char_boundary(end));

        // Stale unwrapped row pointing into the middle of a multibyte char clamps cleanly.
        let stale_unwrapped = super::Row {
            line: 0,
            line_start: 0,
            start: 0,
            end: 2,
            start_x: gpui::px(0.),
            wrapped: false,
        };
        let end = rows.row_end(content, stale_unwrapped);
        assert_eq!(end, 1);
    }
}
