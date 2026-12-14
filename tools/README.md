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
