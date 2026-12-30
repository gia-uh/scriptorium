# Compare the public examples

Use the Python oracle at commit `62dd0e788cf2625c1c995dc0979b5f0cc644267e`. Create a clean oracle archive and install its locked environment. The comparison tool uses pypdf from that environment.

```bash
revision=62dd0e788cf2625c1c995dc0979b5f0cc644267e
scratch=$(mktemp -d)
mkdir "$scratch/oracle"
git archive "$revision" | tar -xf - -C "$scratch/oracle"
(cd "$scratch/oracle" && uv sync --locked --extra pdf)
"$scratch/oracle/.venv/bin/python" tools/compare_cli.py \
  --examples "$scratch/oracle/examples" \
  --reference "$scratch/oracle/.venv/bin/scriptorium" \
  --candidate "$scratch/oracle/.venv/bin/scriptorium" \
  --output "$scratch"
```

The example above is a control with the same executable on both sides. Substitute the absolute candidate executable path to compare another build. Each executable runs in its own copy of the input tree. The tool retains both trees, raw stdout and stderr, command results, and file inventories. It fixes the Python hash seed to stabilize the oracle’s CSS variable ordering and confines Git discovery to each example root.

The comparison checks exit statuses, diagnostics, exported bytes, web artifacts, PDF page geometry and text, links, named destinations, and outlines. Root paths in command diagnostics are normalized. PDF serialization and metadata are ignored. Rendering changes also require visual checks of fonts and layout, and browser behavior requires a browser test.

## Native compatibility inventory

The S09 inventory uses a full Git checkout. Python 3.12 or later with
PyYAML reads the pinned archives without installing the oracle or running a candidate.

```bash
python3 tools/qualify.py inventory
python3 tools/qualify.py inventory --output /tmp/qualification
python3 tools/qualify.py inventory --require-complete
```

The first command reports the following counts on a clean checkout.

```text
56/57 inputs available, 13 PDFs expected, 113400 generated words. Qualification remains unverified.
```

The second command creates a new directory with `inventory.json` and the
generated sources. Each row identifies the input, its dimensions, byte count
and digest. Multiple cases can share an input. Workflow rows measure the
workflow definition. The inventory checks each job against the pinned runner,
matrix, suite commands and step conditions before counting it as available.
The digest covers sorted file names relative to the
input's parent, each followed by a zero byte and the binary SHA-256 digest
of its contents. The report records the checkout revision and the SHA-256
of `tools/qualification.json`. Changes to the case roster, seed or expected
digests require a reviewed pin update in `tools/qualify.py`.

The last command exits 1 because the original external matrix and long-book
inputs have no public inventory. The single pending row represents an
unknown number of external cases. The deterministic book, blog and paper
provide additional cases. The book repeats headings and paragraphs and
links chapters 1, 15 and 30. A missing public input or a changed comparison
source fails even the default command. T0 and T1 check the roster, T2 runs
the fast tests on main, and T3 includes Chromium on release pushes.

### Reference evidence

The [native baseline](https://github.com/gia-uh/scriptorium/commit/d1a79f96a11b3344d771270312e9dce8cb3abcd0)
declares 1.0.0-rc.1. The isolated Python oracle declares 0.14.0.
[PR #62](https://github.com/gia-uh/scriptorium/pull/62) records 114 reduced
rendering assertions, the 13-PDF smoke run and the limits of that evidence.
Its [seven test jobs](https://github.com/gia-uh/scriptorium/actions/runs/50836328753)
and [eight distribution jobs](https://github.com/gia-uh/scriptorium/actions/runs/50836328843)
ran on `ac07b4f67f567906c9e35468ec01d0d877bb8cc7`. The current inventory
measures availability only. It makes no claim of output parity or installation success.

The regression watchlist includes [repeated headings](https://github.com/gia-uh/scriptorium/issues/53),
[execution status](https://github.com/gia-uh/scriptorium/issues/42),
[cache inputs](https://github.com/gia-uh/scriptorium/issues/33),
[restored files](https://github.com/gia-uh/scriptorium/issues/27),
[cache portability](https://github.com/gia-uh/scriptorium/issues/12),
[project tangling](https://github.com/gia-uh/scriptorium/issues/40),
[export paths](https://github.com/gia-uh/scriptorium/issues/41) and
[reader cache isolation](https://github.com/gia-uh/scriptorium/issues/25).
These issues need independent native reproduction.

### Difference decisions

The release budget allows zero unresolved differences. A functional change
or lost content blocks release. The `accepted_differences` register starts
empty. Each entry requires a case ID, both revisions, a cause, evidence and
a written maintainer decision about a representation change or a demonstrated
oracle defect. The compiler comparison already adjusts escaped markers,
duplicate headings and inline punctuation. Those adjustments alone confer
no release approval.

### Private inventory requirements

The current selector cannot read an external inventory. The pending
`original-matrix` row represents an unknown number of cases. The public
report cannot establish full coverage even when every public job passes.

A private runner needs a read-only corpus and a separately approved inventory.
The inventory must identify the original revision, expected case count and
each case's opaque ID, relative input paths, byte counts, SHA-256 digests,
render arguments, expected outputs and comparison criteria. The runner must
verify the inventory digest against an independent approval record and reject
missing, duplicate, extra or changed inputs and paths outside the corpus.

The runner must record the candidate revision and archive digest, the pinned
oracle revision, the host and the results for every case. Missing outputs,
unexecuted cases and unresolved differences block qualification. The private
record must retain the commands, outputs and decisions for each difference.
Only approved aggregate counts and an opaque evidence reference belong in
public CI. The private runner must keep source paths, raw logs, rendered
documents and the inventory outside public checkouts and artifacts.
