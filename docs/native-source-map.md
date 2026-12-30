# Native source maps

The native CLI accepts an optional JSON destination on both render and build.
The path must be new. A caller can use a separate directory for each run.
The following example uses a UTF-8 input without a trailing newline.

```bash
printf 'Été' > sample.md
scriptorium render --no-execute --html --source-map sample.json sample.md
python3 -c 'import json; b=json.load(open("sample.json"))["outputs"][0]["blocks"][0]; print(b["id"], b["source"]["path"], b["source"]["start"], b["source"]["end"])'
```

The example prints the following result.

```text
0 sample.md 0 5
```

The version 1 object records the following fields.

| Field | Meaning |
| --- | --- |
| version, success | The integer version identifies the schema. The Boolean records render success. |
| input_sha256 | The digest covers the exact input file or YAML manifest bytes. An input load failure leaves this field null. |
| sources | Each record carries a project-relative path with slash separators, a zero-based occurrence in input order and the SHA-256 digest of the original file. Mapped files must lie under the project directory. |
| outputs | Each rendered edition has a name, format and ordered array of blocks. Code extraction produces no rendered blocks. |
| diagnostics | Each entry has a severity, code, output name when available and message. Messages can include local paths. |

Each visible content block has a numeric id unique within the report.
The HTML wrapper carries that number in data-source-id. The reader and docs
editions retain it across pages. A heading-only part in docs carries its
marker on the fragment anchor in the neighboring page. Mapped HTML reserves
data-source-id for these markers. An authored attribute with that name
causes a render_error before the CLI writes the edition. PDF records use logical block order and omit
page coordinates. Layout breaks and navigation controls have no editable text.

A recoverable block has generated=false. Its source repeats the source identity
and adds start and end. The interval [start, end) counts original UTF-8 bytes
including internal CRLF pairs and the initial indentation of indented code. It excludes terminating newlines. An editor
checks the file digest before slicing. Variables and citations map to authored
syntax. A rendered character offset does not identify a source byte.
Generated blocks such as appended references and execution results carry
generated=true and source=null.

The CLI reports missing_asset for a missing local asset, including a project
print fallback that succeeds with a warning. Other diagnostics use render_error
or render_warning. A caller checks the exit status, success and diagnostics
before using a report. A failed render may leave partial outputs.
The ordinary command omits the JSON file and HTML markers.

The executable contract test builds synthetic inputs in a temporary directory.

```bash
cargo build --locked -p scriptorium-cli
python3 crates/scriptorium/tests/source-map.py target/debug/scriptorium
```

The [frozen release contract](native-installation.md#frozen-release-evidence)
defines the additional per-output freeze records, diagnostic codes and the
report's release decision.
