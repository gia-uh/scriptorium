# Native release checks

The Python environment supplies test tools only. The compiler tests pin
the ordered HTML structure, formula paths, glyphs and image pixels. Their
negative controls alter text, links, identifiers, formulas and resources.
The freeze tests record and replay results with the native executable.

```bash
uv sync --locked
uv run --locked pytest -q
uv run --locked python tools/qualify.py inventory --require-complete
cargo build --locked --workspace
cargo test --locked --workspace
cargo build --locked --manifest-path examples/pdf-consumer/Cargo.toml
uv run --locked python tools/qualify.py changed --binary target/debug/scriptorium --output changed-evidence
uv run --locked python tools/qualify.py full --binary target/debug/scriptorium --output full-evidence
```

Each output directory must be new. The inventory validates the reviewed
case list, workflow commands, runner matrices and generated input hashes.
The changed selector checks the binary version and records its SHA-256,
platform, Git revision, source mapping, diagnostics, frozen results, PDF
navigation and exports. The full selector also runs all public examples
and checks HTML and PDF for a 30-chapter book, a scientific paper and a
blog. The book check compares all 12,600 sensor values in order and verifies
the chapter and repeated heading destinations. The report in
`inventory.json` distinguishes inputs from executed cases. Separate jobs
exercise browsers, offline hosts, installers and the standalone PDF consumer.

The release job assembles the three native archives, checksum files and
combined installers in one directory. The following commands record and
verify the inventory against the checked-out revision.

```bash
python3 tools/native_release.py prepare target/distrib
python3 tools/native_release.py verify target/distrib
```

The verifier recalculates archive, executable and installer digests. The
operator compares the inventory hash against the approved run. The manual
release does not include signatures or an update feed.

The optional `compare_cli.py` tool accepts two existing executables for
diagnosis. Historical differences remain in [issue 71](https://github.com/gia-uh/scriptorium/issues/71)
and [issue 72](https://github.com/gia-uh/scriptorium/issues/72). The native
checks make no claim of equivalence to the retired engine.
