# Font matching and text layout

The library, manifest and licenses come from
[cosmic-text 0.19.0](https://crates.io/crates/cosmic-text/0.19.0).
The published crate's SHA-256 is
`be17b688510d934ce13f48a2beba700e11583e281e0fda99c22bb256a14eda73`.
The manifest omits the upstream test and benchmark targets and their
development dependencies.

[Font matching](src/font/system.rs) remembers each face's range of
weights, including whether the face has a fixed weight. Loading another
family or style can then reuse this information without reopening every
font on disk. Accessing the mutable font database clears the ranges
alongside the existing match cache.

[Text layout](src/shape.rs) checks whether one style covers the entire
word, in any script. Only words that cross style boundaries need font
checks at each grapheme. Within a run the renderer reuses the first
style up to its boundary, preserving changes in color and spacing.

The same buffer keeps up to 32 HarfRust shaping plans. Six slots caused
repeated plan construction even within a single line of mixed scripts.
The plans describe how to shape a font, without storing the query text.

Upstream leaves out the first part of a line when it reads the other way
from the line, such as the year in "2024 שלום". Here it is laid out.

When updating GPUI, drop the font patch if upstream already reuses the
weight ranges. Compare the first launch and first press of `?` on Linux
with a large font collection. Check mixed-script titles, including at
fractional scale, and run the upstream variable font test with its Inter
fixture. Check the layout patch with the upstream rendering and wrapping
tests. A word with bold ends should look the same whether the middle
uses the default font implicitly or explicitly. Time edits in a long
query mixing Latin and non-Latin scripts. Drop the change to
`layout_spans` once upstream draws the year in "2024 שלום".
