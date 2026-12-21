"""Compare native freeze keys and cache-only rendering with the pinned CLI."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile


CASES = (
    ("loose", "file", "- first\n\n- second\n\n"),
    ("tight", "file", "- first\n- second\n\n"),
    ("continuation-prose", "file", "1. first\n\n   more\n\n2. second\n\nProse.\n\n"),
    ("direct-fence", "file", "- first\n\n- second\n"),
    ("block", "block", "- first\n\n- second\n\n"),
    ("unicode-resets", "file", "Café's “quotes”.\n\n::: abstract\nÉlan.\n:::\n\n"
     "\\newpage\n\n::: newpage\n:::\n\n- ä\n\n- ö\n\n"),
)
CELL = """```python {run}
from pathlib import Path
Path("executed").touch()
print("LIVE_CACHE_OUTPUT")
```
"""
SENTINEL = "LEGACY_RECORD_ONLY_OUTPUT"


def render(cli, root, output, *options):
    command = [str(cli), "render", "article.md", "--html", "-o", output, *options]
    result = subprocess.run(command, cwd=root, capture_output=True, text=True, timeout=60)
    print(f"{command!r} in {root}: exit {result.returncode}", flush=True)
    if result.stderr:
        print(result.stderr, end="")
    result.check_returncode()
    return (root / output).read_text(encoding="utf-8")


def compare(native, oracle, base):
    failures = []
    native_keys = {}
    for case, scope, body in CASES:
        source = f"---\nexecute: {{freeze: {scope}}}\n---\n{body}{CELL}"
        keys = {}
        for side, cli in (("oracle", oracle), ("native", native)):
            root = base / case / side
            root.mkdir(parents=True)
            (root / "article.md").write_text(source, encoding="utf-8")
            live = render(cli, root, "live.html")
            assert "LIVE_CACHE_OUTPUT" in live
            (root / "executed").unlink()
            cache = root / ".scriptorium/freeze.json"
            records = json.loads(cache.read_bytes())
            assert len(records) == 1
            key, record = next(iter(records.items()))
            assert record["stdout"] == "LIVE_CACHE_OUTPUT\n"
            keys[side] = key
            if side == "oracle":
                legacy = records

        native_keys[case] = keys["native"]
        legacy[keys["oracle"]]["stdout"] = SENTINEL + "\n"
        assert SENTINEL not in source
        cache.write_text(json.dumps(legacy), encoding="utf-8")
        before = cache.read_bytes()
        mtime = cache.stat().st_mtime_ns
        frozen = render(native, root, "frozen.html", "--frozen")
        assert not (root / "executed").exists()
        assert cache.read_bytes() == before and cache.stat().st_mtime_ns == mtime
        restored = SENTINEL in frozen
        print(f"{case}: {keys}, replay={restored}", flush=True)
        if keys["oracle"] != keys["native"] or not restored:
            failures.append(case)

    if native_keys["loose"] == native_keys["tight"]:
        failures.append("loose and tight keys collided")
    print(f"{len(CASES)} pairs, {len(failures)} failures", flush=True)
    assert not failures, failures


if __name__ == "__main__":
    native_cli, oracle_cli = (Path(arg).absolute() for arg in sys.argv[1:3])
    if len(sys.argv) == 4:
        compare(native_cli, oracle_cli, Path(sys.argv[3]).absolute())
    else:
        with tempfile.TemporaryDirectory() as scratch:
            compare(native_cli, oracle_cli, Path(scratch))
