//! Line breaks for text with Arabic or Hebrew letters. GPUI wraps a paragraph in the order its
//! letters are drawn, so one that reads right to left would begin with its last line, and most
//! of it would not be drawn at all.

use super::*;
use std::ops::Range;
use unicode_bidi::{BidiClass, Direction, bidi_class, get_base_direction};
use unicode_segmentation::UnicodeSegmentation;

const LEFT_TO_RIGHT_MARK: &str = "\u{200E}";
const RIGHT_TO_LEFT_MARK: &str = "\u{200F}";

pub(crate) fn direction_mark(text: &str, rtl: bool) -> &'static str {
    if (get_base_direction(text) == Direction::Rtl) == rtl {
        ""
    } else if rtl {
        RIGHT_TO_LEFT_MARK
    } else {
        LEFT_TO_RIGHT_MARK
    }
}

/// The style text will have at `size`, for measuring it before it is laid out.
pub(in crate::app) fn sized_style(size: f32, window: &Window) -> TextStyle {
    TextStyle {
        font_size: px(size).into(),
        ..window.text_style()
    }
}

pub(in crate::app) fn reads_right_to_left(text: &str) -> bool {
    use BidiClass::{AL, R, RLE, RLI, RLO};
    text.chars()
        .any(|ch| ch >= '\u{590}' && matches!(bidi_class(ch), R | AL | RLE | RLI | RLO))
}

/// Text with its lines already broken where needed, and where each came from.
pub(in crate::app) struct BrokenText {
    pub(in crate::app) text: SharedString,
    /// Whether an ellipsis stands for the rest of the text.
    pub(in crate::app) cut: bool,
    rows: Vec<Row>,
}

struct Row {
    source: Range<usize>,
    start: usize,
}

impl BrokenText {
    /// Breaks text that reads right to left into lines at most `width` wide. Other text is left
    /// for GPUI to wrap.
    pub(in crate::app) fn new(
        text: SharedString,
        style: &TextStyle,
        width: Pixels,
        window: &Window,
    ) -> Self {
        if !reads_right_to_left(&text) {
            return Self::unbroken(text);
        }
        // GPUI must not wrap these lines again, and it may measure them a little wider.
        let rows = break_rows(&text, style, width - px(0.5), window, false);
        Self::join(&text, rows, false, |_, row| row.into())
    }

    pub(in crate::app) fn unbroken(text: SharedString) -> Self {
        Self {
            text,
            cut: false,
            rows: Vec::new(),
        }
    }

    /// The first `lines` lines, the last one ending in an ellipsis if there are more.
    pub(in crate::app) fn clamped(
        text: &str,
        style: &TextStyle,
        width: Pixels,
        lines: usize,
        window: &Window,
    ) -> Self {
        let mut rows = break_rows(text, style, width, window, false);
        let cut = rows.len() > lines;
        rows.truncate(lines);
        Self::join(text, rows, cut, |index, row| {
            if cut && index + 1 == lines {
                end_with_ellipsis(row, style, width, window)
            } else {
                row.into()
            }
        })
    }

    /// Joins the rows of `text`, each kept in the direction of the whole.
    fn join(
        text: &str,
        rows: Vec<Range<usize>>,
        cut: bool,
        mut draw: impl FnMut(usize, &str) -> String,
    ) -> Self {
        let right_to_left = get_base_direction(text) == Direction::Rtl;
        let mut joined = String::with_capacity(text.len() + rows.len() * 4);
        let rows = rows
            .into_iter()
            .enumerate()
            .map(|(index, source)| {
                if index > 0 {
                    joined.push('\n');
                }
                let row = draw(index, text.get(source.clone()).unwrap_or_default());
                joined.push_str(direction_mark(&row, right_to_left));
                let start = joined.len();
                joined.push_str(&row);
                Row { source, start }
            })
            .collect();
        Self {
            text: joined.into(),
            cut,
            rows,
        }
    }

    pub(in crate::app) fn rows(&self) -> usize {
        self.rows.len()
    }

    /// Where a range of the original text is now. It is empty if that part was cut.
    pub(in crate::app) fn range(&self, range: Range<usize>) -> Range<usize> {
        if self.rows.is_empty() {
            return self.text.floor_char_boundary(range.start)
                ..self.text.floor_char_boundary(range.end);
        }
        let place = |offset: usize, row: Option<&Row>| {
            row.map_or(0, |row| {
                let offset = offset.clamp(row.source.start, row.source.end) - row.source.start;
                self.text.floor_char_boundary(row.start + offset)
            })
        };
        let first = self
            .rows
            .partition_point(|row| row.source.end <= range.start);
        let last = self
            .rows
            .partition_point(|row| row.source.start < range.end)
            .saturating_sub(1);
        let start = place(range.start, self.rows.get(first).or(self.rows.last()));
        start..place(range.end, self.rows.get(last)).max(start)
    }

    /// The links into the original text that are still shown, moved to where they are now.
    pub(in crate::app) fn links<T>(
        &self,
        links: impl IntoIterator<Item = (Range<usize>, T)>,
    ) -> Vec<(Range<usize>, T)> {
        links
            .into_iter()
            .map(|(range, link)| (self.range(range), link))
            .filter(|(range, _)| !range.is_empty())
            .collect()
    }
}

/// How far each part of a line reaches when read in order, whichever way it is drawn.
struct ReadingWidths(Vec<(usize, Pixels)>);

impl ReadingWidths {
    fn new(text: &str, style: &TextStyle, window: &Window) -> Self {
        let layout = window.text_system().layout_line(
            text,
            style.font_size.to_pixels(window.rem_size()),
            &[style.to_run(text.len())],
            None,
        );
        let mut glyphs: Vec<_> = layout
            .runs
            .iter()
            .flat_map(|run| &run.glyphs)
            .map(|glyph| (glyph.index, glyph.position.x))
            .collect();
        glyphs.sort_by_key(|(_, x)| *x);
        let ends = glyphs.iter().skip(1).map(|(_, x)| *x).chain([layout.width]);
        let mut widths: Vec<_> = glyphs
            .iter()
            .zip(ends)
            .map(|((index, x), end)| (*index, end - *x))
            .collect();
        widths.sort_by_key(|(index, _)| *index);
        let mut end = px(0.);
        for (_, width) in &mut widths {
            end += *width;
            *width = end;
        }
        Self(widths)
    }

    fn before(&self, offset: usize) -> Pixels {
        self.0
            .partition_point(|(index, _)| *index < offset)
            .checked_sub(1)
            .map_or(px(0.), |last| self.0[last].1)
    }
}

/// GPUI can wrap left-to-right text directly. For editing, each byte except LF
/// must belong to one row so caret positions still index the original string.
pub(crate) fn editor_rows(
    text: &str,
    style: &TextStyle,
    width: Pixels,
    window: &Window,
) -> Option<Vec<Range<usize>>> {
    (!text.is_ascii() && reads_right_to_left(text))
        .then(|| break_rows(text, style, width, window, true))
}

fn break_rows(
    text: &str,
    style: &TextStyle,
    width: Pixels,
    window: &Window,
    keep_spaces: bool,
) -> Vec<Range<usize>> {
    let mut rows = Vec::new();
    let mut offset = 0;
    for paragraph in text.split('\n') {
        let widths = ReadingWidths::new(paragraph, style, window);
        let words: Vec<_> = paragraph
            .match_indices(' ')
            .map(|(end, _)| end + usize::from(keep_spaces))
            .chain([paragraph.len()])
            .collect();
        let mut start = 0;
        loop {
            let left = widths.before(start);
            let fits = |end: &usize| widths.before(*end) - left <= width;
            let end = words
                .get(words.partition_point(|end| *end <= start)..)
                .and_then(|rest| rest.iter().copied().take_while(fits).last())
                .or_else(|| {
                    // A word longer than a line breaks at its letters.
                    let word = paragraph.get(start..)?;
                    let mut ends = word
                        .grapheme_indices(true)
                        .map(|(index, letter)| start + index + letter.len());
                    let first = ends.next()?;
                    Some(ends.take_while(fits).last().unwrap_or(first))
                })
                .unwrap_or(start);
            if keep_spaces {
                // The space replacing CR in a CRLF belongs to the preceding row.
                let end = if paragraph.get(end..) == Some(" ") {
                    paragraph.len()
                } else {
                    end
                };
                rows.push(offset + start..offset + end);
                start = end;
            } else {
                let row = paragraph.get(start..end).unwrap_or_default();
                rows.push(offset + start..offset + start + row.trim_end().len());
                let rest = paragraph.get(end..).unwrap_or_default();
                start = paragraph.len() - rest.trim_start_matches(' ').len();
            }
            if start >= paragraph.len() {
                break;
            }
        }
        offset += paragraph.len() + 1;
    }
    rows
}

/// As much of `line` as fits in `width` with an ellipsis after it.
pub(super) fn end_with_ellipsis(
    line: &str,
    style: &TextStyle,
    width: Pixels,
    window: &Window,
) -> String {
    const ELLIPSIS: &str = "…";
    let room = width - ReadingWidths::new(ELLIPSIS, style, window).before(ELLIPSIS.len());
    let widths = ReadingWidths::new(line, style, window);
    let mut ends: Vec<_> = line
        .grapheme_indices(true)
        .map(|(index, letter)| index + letter.len())
        .take_while(|end| widths.before(*end) <= room)
        .collect();
    loop {
        let kept = ends.pop().unwrap_or(0);
        let cut = format!("{}{ELLIPSIS}", line.get(..kept).unwrap_or(line));
        // A letter can be wider once it is the last, mostly in Arabic, where it then no
        // longer joins the next one.
        if kept == 0 || ReadingWidths::new(&cut, style, window).before(cut.len()) <= width {
            return cut;
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use gpui::{FontRun, font, px};

    #[test]
    fn hebrew_is_drawn_from_right_to_left() {
        let text_system = gpui_platform::current_platform(false).text_system();
        let font_id = text_system.font_id(&font("Segoe UI")).unwrap();
        for (text, seen) in [
            ("2024 שלום", vec![11, 9, 7, 5, 4, 0, 1, 2, 3]),
            ("ab שלום", vec![0, 1, 2, 9, 7, 5, 3]),
        ] {
            let run = FontRun {
                len: text.len(),
                font_id,
            };
            let line = text_system.layout_line(text, px(16.), &[run]);
            let glyphs = line.runs.iter().flat_map(|run| &run.glyphs);
            let (order, edges): (Vec<_>, Vec<_>) =
                glyphs.map(|glyph| (glyph.index, glyph.position.x)).unzip();
            assert_eq!(order, seen, "{text}");
            assert!(edges.is_sorted(), "{text}: {edges:?}");
            assert!(edges.iter().all(|edge| (px(0.)..line.width).contains(edge)));
        }
    }
}
