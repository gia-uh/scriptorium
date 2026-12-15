# Standalone PDF consumer

This separate Cargo package depends only on `scriptorium-pdf`. The library
and consumer render in Rust. On Linux, building requires pkg-config and the
Fontconfig development library. The fixture uses DejaVu Sans Mono and
Liberation Serif from the distribution font packages.

From the repository root, run the fixture and inspect the resulting PDF
geometry, font embedding, text, named destination and rasterized colors.

```bash
python3 examples/pdf-consumer/check.py
```

The check uses Poppler and PyMuPDF to inspect the PDFs and Python's standard
library to create the image fixture. Install PyMuPDF with
`python3 -m pip install pymupdf==1.26.5` in the environment running the check. It starts the consumer with a different working directory,
reverses the two stylesheet inputs, and removes each required asset while
leaving the matching decoy in place.

To run the consumer directly, stage the files under
`styles/art/mark.png` and `styles/fonts/test.ttf` and pass their absolute root.

```bash
cargo run --locked --manifest-path examples/pdf-consumer/Cargo.toml -- /absolute/fixture-root sample.pdf explicit
```

Use `defaults` for the default page settings. Use `image` or `font` with that
resource absent to see a typed error matched by the example.

An author can set a bookmark label explicitly with a heading attribute and
`bookmark-label: attr(data-outline)`. This preserves the printed prefix of a
heading with generated numbering. Use separate `@font-face` rules for the
actual regular and bold files when exact code typography is required.

The pinned stock engine supports a subset of print CSS. The wrapper prepares
plain and media-qualified imports. Imports with layer or supports qualifiers
produce a resource error. The caller stages local URLs and keeps the asset tree
stable while rendering. External hyperlinks remain clickable.

The `probe` mode renders a separate prepared print input. It uses a named
string sourced from an empty element's data attribute for a repeated plain
text header. This avoids depending on running-element support for the header.
The SVG keeps its source viewBox while its explicit viewport is capped to the
page content width after subtracting the container padding. Both viewport
dimensions use the same scale so the equation and its proof marker keep their
aspect ratio. Keep smaller viewports at their original size.

`check.py` checks the repeated header above body text, the split table, the
page note, link destinations, slide placement, and rendered SVG endpoint and
marker pixels.

For highlighted listings followed by output and prose, set `overflow: visible`
on the listing and output containers. Use `position: static` on listing wrappers
that have no positioned descendants. Stock Umbruch 0.9.1 emits text in overflow-
clipped or relatively positioned containers after later in-flow siblings in the
PDF content stream. Check the prepared listing for overflow and verify its order
with `pdftotext -raw`, including at page breaks.
