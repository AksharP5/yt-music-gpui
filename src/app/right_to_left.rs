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
    !text.is_ascii()
        && text
            .chars()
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

fn layout_line_for(text: &str, style: &TextStyle, window: &Window) -> Arc<LineLayout> {
    window.text_system().layout_line(
        text,
        style.font_size.to_pixels(window.rem_size()),
        &[style.to_run(text.len())],
        None,
    )
}

/// How far each part of a line reaches when read in order, whichever way it is drawn.
struct ReadingWidths(Vec<(usize, Pixels)>);

impl ReadingWidths {
    fn new(text: &str, style: &TextStyle, window: &Window) -> Self {
        Self::from_layout(&layout_line_for(text, style, window))
    }

    fn from_layout(layout: &LineLayout) -> Self {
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

/// Largest grapheme boundary in `line` whose reading width fits in `room`,
/// without allocating, when glyphs are already in reading and visual order.
fn ordered_prefix_fit(line: &str, layout: &LineLayout, room: Pixels) -> Option<usize> {
    let mut glyphs = layout.runs.iter().flat_map(|run| &run.glyphs).peekable();
    let Some(first) = glyphs.peek() else {
        return Some(if px(0.) <= room { line.len() } else { 0 });
    };
    let origin = first.position.x;
    let mut prev = (first.index, origin);
    if line.is_ascii() && !line.as_bytes().contains(&b'\r') {
        let mut kept = 0;
        let mut exceeded = false;
        for glyph in layout.runs.iter().flat_map(|run| &run.glyphs) {
            if glyph.index < prev.0 || glyph.position.x < prev.1 {
                return None;
            }
            if !exceeded {
                if glyph.position.x - origin <= room {
                    kept = glyph.index;
                } else {
                    exceeded = true;
                }
            }
            prev = (glyph.index, glyph.position.x);
        }
        if !exceeded && layout.width - origin <= room {
            kept = line.len();
        }
        return Some(kept);
    }
    for glyph in layout.runs.iter().flat_map(|run| &run.glyphs).skip(1) {
        if glyph.index < prev.0 || glyph.position.x < prev.1 {
            return None;
        }
        prev = (glyph.index, glyph.position.x);
    }
    let mut kept = 0;
    let mut seen_any = false;
    for (index, letter) in line.grapheme_indices(true) {
        let end = index + letter.len();
        while glyphs.next_if(|glyph| glyph.index < end).is_some() {
            seen_any = true;
        }
        let prefix_width = if !seen_any {
            px(0.)
        } else {
            glyphs.peek().map_or(layout.width, |glyph| glyph.position.x) - origin
        };
        if prefix_width > room {
            break;
        }
        kept = end;
    }
    Some(kept)
}

/// GPUI can wrap left-to-right text directly. For editing, each byte except LF
/// must belong to one row so caret positions still index the original string.
pub(crate) fn editor_rows(
    text: &str,
    style: &TextStyle,
    width: Pixels,
    window: &Window,
) -> Option<Vec<Range<usize>>> {
    reads_right_to_left(text).then(|| break_rows(text, style, width, window, true))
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
    let layout = layout_line_for(line, style, window);
    end_with_ellipsis_in_window(line, &layout, style, width, window).0
}

/// Like [`end_with_ellipsis`], reusing an already-shaped layout for `line` and returning
/// the shaped layout for the truncated line ready to paint.
pub(super) fn end_with_ellipsis_layout(
    line: &str,
    layout: &LineLayout,
    style: &TextStyle,
    width: Pixels,
    window: &Window,
) -> Arc<LineLayout> {
    end_with_ellipsis_in_window(line, layout, style, width, window).1
}

fn end_with_ellipsis_in_window(
    line: &str,
    layout: &LineLayout,
    style: &TextStyle,
    width: Pixels,
    window: &Window,
) -> (String, Arc<LineLayout>) {
    let font_size = style.font_size.to_pixels(window.rem_size());
    let text_system = window.text_system();
    end_with_ellipsis_measured(line, layout, width, |text| {
        let shaped = text_system.layout_line(text, font_size, &[style.to_run(text.len())], None);
        (shaped.width, shaped)
    })
}

fn end_with_ellipsis_measured<T>(
    line: &str,
    layout: &LineLayout,
    width: Pixels,
    mut measure: impl FnMut(&str) -> (Pixels, T),
) -> (String, T) {
    const ELLIPSIS: &str = "…";
    let (ellipsis_width, ellipsis_layout) = measure(ELLIPSIS);
    let room = width - ellipsis_width;
    if room < px(0.) {
        return (ELLIPSIS.to_owned(), ellipsis_layout);
    }
    let mut kept = if !reads_right_to_left(line)
        && let Some(kept) = ordered_prefix_fit(line, layout, room)
    {
        kept
    } else {
        let widths = ReadingWidths::from_layout(layout);
        line.grapheme_indices(true)
            .map(|(index, letter)| index + letter.len())
            .take_while(|end| widths.before(*end) <= room)
            .last()
            .unwrap_or(0)
    };
    if kept == 0 {
        return (ELLIPSIS.to_owned(), ellipsis_layout);
    }
    let mut cut = String::with_capacity(kept + ELLIPSIS.len());
    loop {
        cut.clear();
        cut.push_str(line.get(..kept).unwrap_or(line));
        cut.push_str(ELLIPSIS);
        let (cut_width, cut_layout) = measure(&cut);
        // A letter can be wider once it is the last, mostly in Arabic, where it then no
        // longer joins the next one.
        if cut_width <= width {
            return (cut, cut_layout);
        }
        kept = line
            .get(..kept)
            .and_then(|prefix| prefix.grapheme_indices(true).next_back())
            .map_or(0, |(start, _)| start);
        if kept == 0 {
            return (ELLIPSIS.to_owned(), ellipsis_layout);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ReadingWidths, end_with_ellipsis_measured, ordered_prefix_fit};
    use gpui::{FontId, GlyphId, LineLayout, Pixels, ShapedGlyph, ShapedRun, point, px};
    use unicode_segmentation::UnicodeSegmentation;

    fn layout_from_runs(runs: &[&[(usize, f32)]], width: f32, len: usize) -> LineLayout {
        LineLayout {
            font_size: px(16.),
            width: px(width),
            runs: runs
                .iter()
                .enumerate()
                .map(|(font_ix, glyphs)| ShapedRun {
                    font_id: FontId(font_ix),
                    glyphs: glyphs
                        .iter()
                        .map(|&(index, x)| ShapedGlyph {
                            id: GlyphId(0),
                            position: point(px(x), px(0.)),
                            index,
                            is_emoji: false,
                        })
                        .collect(),
                })
                .collect(),
            len,
            ..Default::default()
        }
    }

    fn uniform_ltr_layout(text: &str, advance: f32) -> LineLayout {
        let mut glyphs = Vec::new();
        let mut x = 0.0f32;
        for (index, _) in text.grapheme_indices(true) {
            glyphs.push((index, x));
            x += advance;
        }
        layout_from_runs(&[&glyphs], x, text.len())
    }

    fn end_with_ellipsis_text(
        line: &str,
        layout: &LineLayout,
        width: Pixels,
        mut measure: impl FnMut(&str) -> Pixels,
    ) -> String {
        end_with_ellipsis_measured(line, layout, width, |text| (measure(text), ())).0
    }

    #[test]
    fn ltr_ascii_truncates_at_exact_character_boundaries() {
        let line = "Supercalifragilistic";
        let layout = uniform_ltr_layout(line, 10.);
        let measure = |text: &str| {
            let mut width = 0.0f32;
            for g in text.graphemes(true) {
                width += if g == "…" { 12. } else { 10. };
            }
            px(width)
        };
        assert_eq!(end_with_ellipsis_text(line, &layout, px(5.), measure), "…");
        assert_eq!(end_with_ellipsis_text(line, &layout, px(12.), measure), "…");
        assert_eq!(end_with_ellipsis_text(line, &layout, px(21.), measure), "…");
        assert_eq!(
            end_with_ellipsis_text(line, &layout, px(22.), measure),
            "S…"
        );
        assert_eq!(
            end_with_ellipsis_text(line, &layout, px(55.), measure),
            "Supe…"
        );
        assert_eq!(
            end_with_ellipsis_text(line, &layout, px(250.), measure),
            "Supercalifragilistic…"
        );

        let widths = ReadingWidths::from_layout(&layout);
        for room_px in 0..=220 {
            let room = px(room_px as f32);
            let expected = line
                .grapheme_indices(true)
                .map(|(index, letter)| index + letter.len())
                .take_while(|end| widths.before(*end) <= room)
                .last()
                .unwrap_or(0);
            assert_eq!(
                ordered_prefix_fit(line, &layout, room),
                Some(expected),
                "ASCII mismatch at room={room_px}"
            );
        }
    }

    #[test]
    fn ltr_multibyte_utf8_emoji_and_ligatures_preserve_grapheme_boundaries() {
        // Multi-byte Latin, combining accent, ZWJ family emoji, flag, and CJK across runs.
        let line = "café e\u{0301} 👨‍👩‍👧‍👦 🇺🇸 漢字";
        let mut runs: Vec<ShapedRun> = Vec::new();
        let mut cursor = 0.0f32;
        for (index, g) in line.grapheme_indices(true) {
            let font_id = FontId(usize::from(!g.is_ascii()));
            let step = if g.is_ascii() { 8. } else { 16. };
            if runs.last().is_none_or(|r| r.font_id != font_id) {
                runs.push(ShapedRun {
                    font_id,
                    glyphs: Vec::new(),
                });
            }
            let target = runs.last_mut().unwrap();
            target.glyphs.push(ShapedGlyph {
                id: GlyphId(0),
                position: point(px(cursor), px(0.)),
                index,
                is_emoji: !g.is_ascii(),
            });
            if g == "e\u{0301}" {
                target.glyphs.push(ShapedGlyph {
                    id: GlyphId(1),
                    position: point(px(cursor + 2.), px(0.)),
                    index: index + 1,
                    is_emoji: false,
                });
            }
            cursor += step;
        }
        let layout = LineLayout {
            font_size: px(16.),
            width: px(cursor),
            runs,
            len: line.len(),
            ..Default::default()
        };

        let widths = ReadingWidths::from_layout(&layout);
        for room_px in 0..=(cursor as i32 + 10) {
            let room = px(room_px as f32);
            let expected = line
                .grapheme_indices(true)
                .map(|(index, letter)| index + letter.len())
                .take_while(|end| widths.before(*end) <= room)
                .last()
                .unwrap_or(0);
            assert_eq!(
                ordered_prefix_fit(line, &layout, room),
                Some(expected),
                "mismatch at room={room_px}"
            );
        }

        let measure = |text: &str| {
            let mut width = 0.0f32;
            for g in text.graphemes(true) {
                width += if g == "…" {
                    10.
                } else if g.is_ascii() {
                    8.
                } else {
                    16.
                };
            }
            px(width)
        };
        // Prefix widths: "café e\u{0301} " = 72, + "👨‍👩‍👧‍👦" = 88, + " 🇺🇸" = 112; "…" = 10.
        // Cuts cleanly before and after multi-codepoint emojis without splitting graphemes.
        assert_eq!(
            end_with_ellipsis_text(line, &layout, px(90.), measure),
            "café e\u{0301} …"
        );
        assert_eq!(
            end_with_ellipsis_text(line, &layout, px(98.), measure),
            "café e\u{0301} 👨‍👩‍👧‍👦…"
        );
        assert_eq!(
            end_with_ellipsis_text(line, &layout, px(122.), measure),
            "café e\u{0301} 👨‍👩‍👧‍👦 🇺🇸…"
        );

        // Ligature covering "fi" (bytes 0..2) in "fia" must agree with ReadingWidths.
        let ligature = "fia";
        let lig_layout = layout_from_runs(&[&[(0, 0.), (2, 11.)]], 19., ligature.len());
        let lig_widths = ReadingWidths::from_layout(&lig_layout);
        for room_px in 0..=25 {
            let room = px(room_px as f32);
            let expected = ligature
                .grapheme_indices(true)
                .map(|(index, letter)| index + letter.len())
                .take_while(|end| lig_widths.before(*end) <= room)
                .last()
                .unwrap_or(0);
            assert_eq!(
                ordered_prefix_fit(ligature, &lig_layout, room),
                Some(expected)
            );
        }

        // Leading zero-width LRM mark before ASCII fits even at zero remaining width.
        let marked = "\u{200E}abc";
        let marked_layout = layout_from_runs(&[&[(3, 0.), (4, 8.), (5, 16.)]], 24., marked.len());
        assert_eq!(ordered_prefix_fit(marked, &marked_layout, px(0.)), Some(3));
        assert_eq!(ordered_prefix_fit(marked, &marked_layout, px(8.)), Some(4));
    }

    #[test]
    fn rtl_arabic_truncates_in_reading_order_and_shrinks_when_final_form_widens() {
        // Four Arabic letters "مرحبا" (2 bytes each, 10 bytes total), drawn visually right-to-left.
        let line = "مرحبا";
        // Visual order from x=0: ا(8), ب(6), ح(4), ر(2), م(0), each 10px wide when joined.
        let layout = layout_from_runs(
            &[&[(8, 0.), (6, 10.), (4, 20.), (2, 30.), (0, 40.)]],
            50.,
            line.len(),
        );
        // Out-of-order glyphs must decline the ordered fast path.
        assert_eq!(ordered_prefix_fit(line, &layout, px(30.)), None);

        // Simulate Arabic final-form widening: cutting after "مرح" widens the last glyph by +6px
        // so "مرح…" measures 30 + 6 + 10 = 46px (> 42px), forcing a step back to "مر…".
        let measure = |text: &str| -> Pixels {
            if text == "…" {
                return px(10.);
            }
            if text == "مرح…" {
                return px(46.);
            }
            let letters = text.graphemes(true).filter(|g| *g != "…").count();
            px(letters as f32 * 10. + 10.)
        };

        // Room = 42 - 10 = 32px: initial reading fit selects "مرح" (30px <= 32px),
        // then final-form widening (46px > 42px) steps back one grapheme to "مر…".
        assert_eq!(
            end_with_ellipsis_text(line, &layout, px(42.), measure),
            "مر…"
        );
        // At 46px, "مرح…" fits exactly.
        assert_eq!(
            end_with_ellipsis_text(line, &layout, px(46.), measure),
            "مرح…"
        );
    }

    #[cfg(windows)]
    #[test]
    fn hebrew_is_drawn_from_right_to_left() {
        use gpui::{FontRun, font};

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
