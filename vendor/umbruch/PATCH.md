# Local Umbruch patch

Source: `https://github.com/manuel-rhdt/umbruch` at
`834af439f219a81342b7b5bfd6cc98b4c6f53229` (version 0.9.1).

`src/layout/text/fallback.rs` previously selected a single font for a script
run by counting how many clusters each candidate covered. A fallback chosen
for one unsupported cluster could therefore replace surrounding prose that the
author's selected `font-family` face already covered. `cluster_fonts` now
keeps each grapheme cluster in the first font that covers it: the selected
face for supported clusters and the fallback only for unsupported clusters.
The PDF writer in `src/pdf.rs` encodes non-ASCII destination names as
UTF-16BE with a byte order mark. Poppler and pypdf misread the previous
raw UTF-8 bytes in accented chapter IDs. ASCII names retain their bytes.

Two layout defects found through the book theme's named pages and justified text
are also fixed here:

- `InlineFormattingContext::ensure_atoms` now remembers the line width and
  containing height its inline `inline-block` boxes were sized for. When a later
  layout asks for another width, the boxes are sized again from the pristine
  inline context (and a root layout at a new width clears the layout caches and
  measured paragraph widths). A wide full-page master with `margin: 0` no longer
  leaves display math or other inline SVGs at their natural width on the normal
  pages of the book.
- `FindPossibleLineBreaks` records whitespace that does not create a break
  opportunity (inside `white-space: nowrap` and preserved spaces) as a
  justification tie, so `space_count` counts every space that `draw_piece`
  stretches. Justified prose with a nowrap span no longer stretches its other
  spaces too far or crosses the right margin.

The bundled font files under `resources/fonts/bundled` are required by the
`embedded-fonts` feature and were copied from the same pinned Git tree.
