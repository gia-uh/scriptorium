# Native document compilation

Load a Markdown file or a YAML manifest with `Input::load`, then pass the input
and `Options` to `compile`. The resulting publication contains ordered HTML
blocks, source occurrences and line spans, code directives, an anchor and
counter index, and the URL and local path for each required document asset.
`Publication::html` emits a complete HTML document.

A consumer resolves relative document URLs from `publication.input.asset_base`.
For a project that is the resolved manifest directory. For Markdown it is the
resolved file's parent. Theme stylesheet assets use each theme's own root.
Built-in theme CSS and fonts are embedded. Local theme assets use file URLs.
Project stylesheets are appended in source order and retain document-relative
URLs. Image transcoding, reader and docs paths, and executable code selection
are handled by the corresponding consumers.

The core probe uses the same public library entry points.

```bash
cargo run --locked -p scriptorium-core --example compile -- document.md
```

## Dependencies and bundled resources

The workspace lockfile pins the full Rust dependency graph.

| Dependency | Locked version | License | Purpose |
| --- | --- | --- | --- |
| base64 | 0.22.1 | MIT OR Apache-2.0 | Embedded theme assets |
| flate2 | 1.1.11 | MIT OR Apache-2.0 | Decompress built-in themes |
| html5gum | 0.8.4 | MIT | HTML tokens and source spans for publication indexing |
| pulldown-cmark | 0.13.4 | MIT | CommonMark event stream, tables and math delimiters |
| regex | 1.13.2 | MIT OR Apache-2.0 | Source directives and token recognition |
| roxmltree | 0.21.3 | MIT OR Apache-2.0 | Tagged MathJax SVG geometry |
| rquickjs | 0.11.0 | MIT | Embedded JavaScript engine |
| serde_yaml | 0.9.34 | MIT OR Apache-2.0 | YAML input and theme metadata |
| syntect | 5.3.0 | MIT | Offline syntax definitions and highlighting |
| tar | 0.4.47 | MIT OR Apache-2.0 | Read built-in resource archive |
| url | 2.5.9 | MIT OR Apache-2.0 | File URL resolution |

`resources/mathjax_bundle.js` comes from QuickJax 0.1.0 (MIT), with MathJax and
MathJax Modern Font 4.0.0-beta.7 (Apache-2.0). It runs in process without access
to files, subprocesses or the network. The wrapper prepares tagged display
geometry for HTML renderers while keeping the original glyph paths and paint
order. It gives repeated formulas separate local SVG definitions.

`resources/themes.tar.gz` packages the repository's `themes/` directory.
Theme assets retain their existing licenses, including the SIL Open Font
License for Inter, JetBrains Mono, Source Serif 4 and Space Grotesk. The
Liberation Serif license is carried beside its fonts inside the archive.
Recreate the archive after changing a built-in resource.

```bash
# Pack themes reproducibly from the repository root
tar --sort=name --mtime=@0 --owner=0 --group=0 -czf crates/scriptorium-core/resources/themes.tar.gz -C themes .
```

## Differential compiler regression

The ordered-source fixture compares the complete ordered body event stream,
including paragraph text, inline code and markup, heading IDs, TOC links and
page-counter targets. It checks SVG glyph paths and their local targets
separately because tagged displays use prepared geometry.

At the pinned Python revision `62dd0e788cf2625c1c995dc0979b5f0cc644267e`,
the figure-reference preprocessor rewrites the fixture's escaped
`\@fig-literal` into a text fragment resembling an opening tag and a stray
closing tag. The comparison corrects only that exact oracle fragment at the
two source occurrences. The adjacent unescaped reference remains an anchor,
and the inline code retains the literal spelling. The gate checks all
surrounding text and tags.

Pinned print HTML uses `methods` twice, including in its TOC, while pinned
docs assigns the second chapter the public page slug `methods-2`. The gate
asserts both pinned behaviors and expects native HTML to use `methods` and
`methods-2` as distinct IDs, TOC destinations and page-counter targets. The
authored `chap-start` ID is compared verbatim. The oracle expectation also
includes the native no-wrap span for the fixture's inline formula and comma.

The native-core CI job runs `tests/compare.py` against the real core example.
It checks both document asset roots from an unrelated working directory and
requires each independently mutated HTML output to fail for its intended
reason.
