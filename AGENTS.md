# Scriptorium

Rust is the only supported engine. The workspace builds the CLI in
`crates/scriptorium`, the document compiler in `crates/scriptorium-core`
and the renderer in `crates/scriptorium-pdf`. The renderer uses the local
changes documented in `vendor/umbruch/PATCH.md`. The shared themes, fonts
and browser resources remain part of the native distribution.

Python runs test tools and user code blocks. The retired engine remains in
the [v0.14.0 tree](https://github.com/gia-uh/scriptorium/tree/v0.14.0).
Earlier design notes and Python implementation references in the format guides
describe that version. The native installation and source map guides describe
the current CLI.

## Development

Contributors use English and conventional commits. Each commit covers one
logical change. The team runs `uv run --locked pytest` before committing,
plus the affected native tests. Visual changes require inspection of the
actual output, including geometry and embedded fonts for PDFs. Themes own
presentation and numbering. The CLI, native libraries and browser tests
exercise the same document formats.

## Release

The release procedure lives in `know-how/releasing.md`. The test inventory
and native qualification commands live in `tools/README.md`. Version 1.0
supports manual installation only.
