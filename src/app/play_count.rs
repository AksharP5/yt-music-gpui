//! Bylines that show a play count whole or not at all, as a cut number reads as a different one.

use crate::catalog::CreditRun;
use gpui::{prelude::*, *};

/// The drawn widths of a byline's columns, and of the marks and gaps around them.
#[derive(Default)]
pub(crate) struct ColumnWidths {
    pub columns: Vec<Pixels>,
    pub fixed: Pixels,
}

impl ColumnWidths {
    /// Whether the first column is whole in a line `available` wide, where each column may take
    /// an equal share and what the others leave.
    fn first_fits(&self, available: Pixels) -> bool {
        let Some((first, rest)) = self.columns.split_first() else {
            return true;
        };
        let room = available - self.fixed;
        let left = rest.iter().fold(room, |left, width| left - *width);
        *first <= left.max(room / self.columns.len() as f32)
    }
}

/// The byline without the play count that ends its artist column, if it has one.
pub(crate) fn without_play_count(columns: &[Vec<CreditRun>]) -> Option<Vec<Vec<CreditRun>>> {
    let (first, rest) = columns.split_first()?;
    let [
        artist @ ..,
        CreditRun::Plain(separator),
        CreditRun::Plain(count),
    ] = &first[..]
    else {
        return None;
    };
    let counted = !artist.is_empty()
        && separator.trim() == "•"
        && (count.ends_with(" plays") || count.ends_with(" views"));
    counted.then(|| {
        std::iter::once(artist.to_vec())
            .chain(rest.iter().cloned())
            .collect()
    })
}

/// Draws `counted` where its play count fits, and `uncounted` elsewhere.
pub(crate) fn whole_play_count(
    counted: Div,
    uncounted: Div,
    widths: ColumnWidths,
    height: Pixels,
) -> Canvas<AnyElement> {
    canvas(
        move |bounds, window, cx| {
            let line = if widths.first_fits(bounds.size.width) {
                counted
            } else {
                uncounted
            };
            let mut line = line.w_full().into_any_element();
            line.prepaint_as_root(
                bounds.origin,
                bounds.size.map(AvailableSpace::Definite),
                window,
                cx,
            );
            line
        },
        |_, mut line, window, cx| line.paint(window, cx),
    )
    .w_full()
    .h(height)
}
