# Local Umbruch patch

Source: `https://github.com/manuel-rhdt/umbruch` at
`834af439f219a81342b7b5bfd6cc98b4c6f53229` (version 0.9.1).

`src/layout/text/fallback.rs` previously selected a single font for a script
run by counting how many clusters each candidate covered. A fallback chosen
for one unsupported cluster could therefore replace surrounding prose that the
author's selected `font-family` face already covered. `cluster_fonts` now
keeps each grapheme cluster in the first font that covers it: the selected
face for supported clusters and the fallback only for unsupported clusters.
The rest of the crate is the upstream source unchanged.

The bundled font files under `resources/fonts/bundled` are required by the
`embedded-fonts` feature and were copied from the same pinned Git tree.
