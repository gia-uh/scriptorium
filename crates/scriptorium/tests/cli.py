"""Integration checks against the native binary and disposable workspaces."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile


def fixture(root, name, text):
    path = root / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    return path


def invoke(binary, root, *args, status=0):
    proc = subprocess.run(
        [binary, *args], cwd=root, capture_output=True, text=True, timeout=30
    )
    assert proc.returncode == status, (args, proc.returncode, proc.stdout, proc.stderr)
    return proc


def render_status(binary, root, oracle=None):
    cases = (
        (("missing.md",), 1, "missing.md"),
        (("missing.md", "--html"), 1, "missing.md"),
        (("missing.yaml",), 1, "missing.yaml"),
        (("bad-chapter.yaml",), 1, "missing-chapter.md"),
        (("paper.md", "--format", "invalid"), 2, "format"),
        (("project.yaml", "--only", "absent"), 2, "absent"),
        (("project.yaml", "-o", "override"), 2, "output"),
    )
    fixture(root, "bad-chapter.yaml", "files: [missing-chapter.md]\n")
    fixture(root, "paper.md", "# Paper\n")
    fixture(root, "project.yaml", """
files: [paper.md]
outputs:
  print: {format: pdf}
  reader: {format: html}
""")
    before = {path.name: path.read_bytes() for path in root.iterdir()}
    for arguments, status, diagnostic in cases:
        for runner in (binary, oracle) if oracle else (binary,):
            result = invoke(runner, root, "render", *arguments, status=status)
            assert not result.stdout and diagnostic in result.stderr, result
            assert {path.name: path.read_bytes() for path in root.iterdir()} == before



def tangle(binary, root):
    fixture(root, "Chapter 2.md", """```python {export=court.py}
print("{{piece}}")
```

::: checkpoint serve
A paragraph with *an emphasis*.
:::

```python {name=items}
```

```python {append=items}
one = 1

two = 2
```

```python {name=nested}
    <<items>>
```

```python {export=more.py}
def game():
    <<nested>>
```

~~~text
::: checkpoint ignored
:::
~~~

A comment starts here <!--
::: checkpoint ignored
:::
-->

Literal ``<!--`` does not start a comment.
""")
    fixture(root, "Prose.md", "Prose")
    fixture(root, "project.yml", """files: [Chapter 2.md, Prose.md, Prose.md]
vars: {piece: paddle}
outputs:
  print: {format: pdf}
  examples: {format: tangle, checkpoints: true}
  final: {format: tangle}
""")
    assert invoke(binary, root, "tangle", "--list-checkpoints", "project.yml").stdout == "Chapter 2/serve\n"
    invoke(binary, root, "tangle", "--checkpoint", "serve", "-d", "standalone", "Chapter 2.md")
    assert (root / "standalone/court.py").read_bytes() == b'print("{{piece}}")\n'
    invoke(binary, root, "tangle", "--checkpoint", "Chapter 2/serve", "-d", "selected", "project.yml")
    assert (root / "selected/court.py").read_bytes() == b'print("paddle")\n'
    invoke(binary, root, "tangle", "--all-checkpoints", "-d", "all", "project.yml")
    for verb in ("build", "render"):
        invoke(binary, root, verb, "project.yml", "--only", "examples", "--only", "final", "--no-execute")
        for path in (root / "all").rglob("*.py"):
            assert path.read_bytes() == (root / "examples" / path.relative_to(root / "all")).read_bytes()
    assert (root / "examples/Chapter 2/serve/court.py").read_bytes() == b'print("paddle")\n'
    assert (root / "final/more.py").read_bytes() == b"def game():\n        one = 1\n\n        two = 2\n"

    missing = root / "all/Chapter 2/court.py"
    changed = root / "all/Chapter 2/serve/court.py"
    missing.unlink()
    changed.write_bytes(b"changed")
    drift = invoke(binary, root, "tangle", "--all-checkpoints", "--test", "-d", "all", "project.yml", status=1)
    assert set(drift.stdout.splitlines()) == {"Chapter 2/court.py", "Chapter 2/serve/court.py"}
    assert not missing.exists() and changed.read_bytes() == b"changed"
    invoke(binary, root, "tangle", "--all-checkpoints", "-d", "all", "project.yml")
    invoke(binary, root, "tangle", "--all-checkpoints", "--test", "-d", "all", "project.yml")

    fixture(root, "repeat.md", "```python {export}\nx = 1\n```\n")
    fixture(root, "repeat.yaml", """files: [repeat.md, repeat.md]
outputs: {plain: {format: tangle}, staged: {format: tangle, checkpoints: true}}
""")
    invoke(binary, root, "tangle", "repeat.yaml")
    assert (root / "repeat.py").read_bytes() == b"x = 1\nx = 1\n"
    invoke(binary, root, "build", "repeat.yaml", "--only", "plain")
    assert (root / "plain/repeat.py").read_bytes() == b"x = 1\nx = 1\n"
    for args in (
        ("tangle", "--list-checkpoints", "repeat.yaml"),
        ("tangle", "--checkpoint", "repeat/missing", "repeat.yaml"),
        ("tangle", "--all-checkpoints", "repeat.yaml"),
        ("build", "--only", "staged", "repeat.yaml"),
    ):
        result = invoke(binary, root, *args, status=2)
        assert not result.stdout and "files[1]" in result.stderr and "files[2]" in result.stderr
    assert not (root / "staged").exists()

    fixture(root, "fragment.md", "```python {name=value}\nx = 2\n```\n")
    fixture(root, "program.md", "```python {export=game/main.py}\n<<value>>\n```\n")
    fixture(root, "combined.yaml", "files: [program.md, fragment.md]")
    invoke(binary, root, "tangle", "combined.yaml", "-d", "combined")
    assert (root / "combined/game/main.py").read_bytes() == b"x = 2\n"
    assert (root / "combined/game/__init__.py").is_file()
    assert not (root / "combined/__init__.py").exists()


def tangle_drift(binary, root):
    source = "tools.md"
    command = ("tangle", "--test", "-d", "exports", source)
    fixture(root, source, "# No exports\n")
    empty = invoke(binary, root, *command, status=2)
    assert "no exports in selected snapshot" in empty.stderr
    assert not (root / "exports").exists()

    program = "```python {export=tools/main.py}\nvalue = 1\n```\n"
    fixture(root, source, program)
    missing = invoke(binary, root, *command, status=1)
    assert missing.stderr.strip() == "tangle drift: tools/main.py"
    assert not (root / "exports").exists()
    invoke(binary, root, "tangle", "-d", "exports", source)
    initializer = root / "exports/tools/__init__.py"
    assert initializer.read_bytes() == b""
    initializer.unlink()
    invoke(binary, root, *command)
    assert not initializer.exists()
    initializer.write_bytes(b"# Custom initializer\n")
    invoke(binary, root, *command)
    invoke(binary, root, "tangle", "-d", "exports", source)
    assert initializer.read_bytes() == b"# Custom initializer\n"

    fixture(root, source, program + "```python {export=tools/__init__.py}\nvalue = 2\n```\n")
    changed = invoke(binary, root, *command, status=1)
    assert changed.stderr.strip() == "tangle drift: tools/__init__.py"
    assert initializer.read_bytes() == b"# Custom initializer\n"
    initializer.unlink()
    missing = invoke(binary, root, *command, status=1)
    assert missing.stderr.strip() == "tangle drift: tools/__init__.py"
    assert not initializer.exists()


def checkpoint_boundaries(binary, root):
    early = "```python {export=court.py}\nprint(1)\n```\n\n::: checkpoint early\n:::\n\n"
    manifest = fixture(root, "Book Plan.yaml", "files: [Chapter 2.md]\n")
    for marker, line, diagnostic in (
        ("> ::: checkpoint nested\n> :::\n", 8, "nested"),
        ("- item\n\n  ::: checkpoint nested\n  :::\n", 10, "nested"),
        ("1. item\n\n   ::: checkpoint BAD\n   :::\n", 10, "nested"),
        ("- ::: checkpoint nested\n  :::\n", 8, "nested"),
        ("::: callout\n::: checkpoint nested\n:::\n:::\n", 9, "nested"),
        ("::: checkpoint early\n:::\n", 8, "duplicate"),
        ("::: checkpoint BAD\n:::\n", 8, "malformed"),
    ):
        source = fixture(root, "Chapter 2.md", early + marker)
        for path, label in ((source, "early"), (manifest, "Chapter 2/early")):
            for options in (
                ("--list-checkpoints",),
                ("--checkpoint", label, "-d", "output"),
                ("--all-checkpoints", "-d", "output"),
                (),
            ):
                proc = invoke(binary, root, "tangle", *options, path, status=2)
                assert f"Chapter 2.md:{line}:" in proc.stderr and diagnostic in proc.stderr
                assert not proc.stdout and not (root / "output").exists()
                assert not (root / "court.py").exists()

    for sample in (
        "> ```text\n> ::: checkpoint literal\n> :::\n> ```\n",
        "- item\n\n      ::: checkpoint literal\n      :::\n",
        "    ::: checkpoint literal\n    :::\n",
        "<pre>\n::: checkpoint literal\n:::\n</pre>\n",
        "<!--\n::: checkpoint literal\n:::\n-->\n",
        "A `literal\n::: checkpoint literal\n:::\nexample`.\n",
        "- item\n",
        "> quote\n",
    ):
        source = fixture(root, "Chapter 2.md", early + sample + "::: checkpoint valid\n:::\n")
        assert invoke(binary, root, "tangle", "--list-checkpoints", source).stdout == "early\nvalid\n"
        invoke(binary, root, "tangle", "--checkpoint", "valid", "-d", "output", source)
        assert (root / "output/court.py").read_bytes() == b"print(1)\n"

    for bad in ("{append=missing}\nwrong", "{export=late.py}\n<<missing>>"):
        source = fixture(
            root, "Chapter 2.md",
            early + f"```python {bad}\n```\n\n::: checkpoint late\n:::\n",
        )
        for path, early_label, late_label in (
            (source, "early", "late"), (manifest, "Chapter 2/early", "Chapter 2/late")
        ):
            invoke(binary, root, "tangle", "--checkpoint", early_label, "-d", "output", path)
            for options in (("--checkpoint", late_label), (), ("--all-checkpoints",)):
                proc = invoke(binary, root, "tangle", *options, "-d", "invalid", path, status=2)
                assert "Chapter 2.md:8" in proc.stderr and "'missing'" in proc.stderr
                assert not (root / "invalid").exists()
            assert (root / "output/court.py").read_bytes() == b"print(1)\n"


def checkpoint_descriptions(binary, root):
    source = fixture(root, "chapter.md", "::: checkpoint bad\n::: note\nx\n:::\n:::\n")
    proc = invoke(binary, root, "tangle", "--list-checkpoints", source, status=2)
    assert "chapter.md:1:" in proc.stderr and not proc.stdout

    early = "```python {export=court.py}\nprint(1)\n```\n\n::: checkpoint early\n:::\n\n"
    manifest = fixture(root, "project.yaml", """files: [chapter.md]
outputs:
  examples: {format: tangle, dir: output, checkpoints: true}
  plain: {format: tangle, dir: output}
""")
    for body in (
        "::: note\nx\n:::\n",
        "A paragraph.\n::: callout\nx\n:::\n",
        "::: checkpoint inner\n:::\n",
        "::: newpage\n:::\n",
        "First paragraph.\n\nSecond paragraph.\n",
        "```text\nexample\n```\n",
        "    indented code\n",
    ):
        fixture(root, source.name, early + "::: checkpoint late\n" + body + ":::\n")
        commands = []
        for path, label in ((source, "early"), (manifest, "chapter/early")):
            proc = invoke(binary, root, "tangle", "--list-checkpoints", path, status=2)
            assert "chapter.md:8:" in proc.stderr and not proc.stdout
            for options in (("--checkpoint", label), ("--all-checkpoints",), (), ("--test",)):
                commands.append(("tangle", *options, "-d", "output", path))
        for verb in ("build", "render"):
            for name in ("examples", "plain"):
                commands.append((verb, manifest, "--only", name, "--no-execute"))
        output = root / "output"
        for args in commands:
            proc = invoke(binary, root, *args, status=2)
            assert "chapter.md:8:" in proc.stderr and not proc.stdout
            assert not output.exists()
        sentinels = {
            "court.py", "early/court.py", "chapter/court.py", "chapter/early/court.py",
            "neighbor.txt",
        }
        for name in sentinels:
            fixture(root, f"output/{name}", "sentinel\n")
        before = {p.relative_to(output): p.stat().st_mtime_ns for p in output.rglob("*")}
        for args in commands:
            proc = invoke(binary, root, *args, status=2)
            assert "chapter.md:8:" in proc.stderr and not proc.stdout
            assert {p.relative_to(output): p.stat().st_mtime_ns for p in output.rglob("*")} == before
            assert all((output / name).read_bytes() == b"sentinel\n" for name in sentinels)
        for name in sentinels:
            (output / name).unlink()
        for name in ("chapter/early", "chapter", "early"):
            (output / name).rmdir()
        output.rmdir()

    positive = """::: checkpoint formatted
**Bold** and [a link](https://example.org), with `::: note`.
A multiline `literal
::: callout
:::
example`.
:::
"""
    fixture(root, source.name, early + positive)
    proc = invoke(binary, root, "tangle", "--list-checkpoints", source)
    assert proc.stdout == "early\nformatted\n"
    invoke(binary, root, "tangle", "--checkpoint", "formatted", "-d", "output", source)
    assert (root / "output/court.py").read_bytes() == b"print(1)\n"
    invoke(binary, root, "build", manifest, "--only", "examples")
    for path in ("chapter/court.py", "chapter/early/court.py", "chapter/formatted/court.py"):
        assert (root / "output" / path).read_bytes() == b"print(1)\n"


def checkpoint_arguments(binary, root):
    source = '```python {export=court.py}\nprint("{{piece}}")\n```\n\n::: checkpoint serve\n:::\n'
    fixture(root, "Chapter 2.md", source)
    fixture(root, "Book Plan.yaml", "files: [Chapter 2.md]\nvars: {piece: paddle}\n")
    invoke(binary, root, "tangle", "--checkpoint=Chapter 2/serve", "--", "./Book Plan.yaml")
    assert (root / "court.py").read_bytes() == b'print("paddle")\n'
    invoke(binary, root, "tangle", "--checkpoint=serve", "--", "Chapter 2.md")
    assert (root / "court.py").read_bytes() == b'print("{{piece}}")\n'
    chapter = "-Chapter $'2.md"
    manifest = "-Book $'Plan.yml"
    fixture(root, chapter, source)
    fixture(root, manifest, f'files: ["{chapter}"]\nvars: {{piece: paddle}}\n')
    label = chapter.removesuffix(".md") + "/serve"
    for selector in (("--checkpoint", label), ("--checkpoint=" + label,)):
        invoke(binary, root, "tangle", *selector, "--", manifest)
        assert (root / "court.py").read_bytes() == b'print("paddle")\n'
    for selector in (
        ("--checkpoint=",), ("--checkpoint=-1",), ("--checkpoint", "--"),
        ("--checkpoint", label, "--checkpoint=" + label),
        ("--checkpoint=" + label, "--list-checkpoints"),
    ):
        invoke(binary, root, "tangle", *selector, "--", manifest, status=2)
        assert (root / "court.py").read_bytes() == b'print("paddle")\n'


def invalid(binary, root):
    early = "```python {export=out.py}\nx = 1\n```\n\n::: checkpoint serve\n:::\n"
    fixture(root, "bad.md", early + "\n```python {export=out.py}\n<<missing>>\n```\n")
    invoke(binary, root, "tangle", "--checkpoint", "serve", "-d", "published", "bad.md")
    early_file = root / "published/out.py"
    before = early_file.read_bytes()
    result = invoke(binary, root, "tangle", "--all-checkpoints", "-d", "published", "bad.md", status=2)
    assert "bad.md:8 [final] out.py: undefined fragment 'missing'" in result.stderr
    assert early_file.read_bytes() == before and not (root / "published/serve").exists()
    for tail, message in (
        ("::: checkpoint serve\n:::\n", "duplicate checkpoint"),
        ("::: checkpoint Invalid\n:::\n", "malformed"),
        ("::: checkpoint valid\n", "malformed"),
        (":::: group\n::: checkpoint nested\n:::\n::::\n", "nested"),
    ):
        fixture(root, "bad.md", early + tail)
        result = invoke(binary, root, "tangle", "--checkpoint", "serve", "bad.md", status=2)
        assert message in result.stderr
    fixture(root, "bad.md", early)
    result = invoke(binary, root, "tangle", "--checkpoint", "absent", "bad.md", status=2)
    assert "valid choices: serve" in result.stderr
    for extra in (("-d", "absent"), ("--test",), ("--all-checkpoints",)):
        invoke(binary, root, "tangle", "--list-checkpoints", *extra, "bad.md", status=2)
    assert not (root / "absent").exists()

    for destination in ("serve/out.py", "serve/./out.py", "serve/dir/../out.py"):
        fixture(root, "bad.md", early + f"```python {{export={destination}}}\nx = 2\n```\n")
        for dest in ("absent", "sentinel"):
            sentinel = fixture(root, "sentinel/serve/out.py", "sentinel")
            outcome = invoke(binary, root, "tangle", "--all-checkpoints", "-d", dest, "bad.md", status=2)
            assert "conflicting destinations" in outcome.stderr and "bad.md:1" in outcome.stderr
            assert not (root / "absent").exists() and sentinel.read_text() == "sentinel"
    fixture(root, "blocked/serve", "not a directory")
    outcome = invoke(binary, root, "tangle", "--all-checkpoints", "-d", "blocked", "bad.md", status=2)
    assert "expected a directory" in outcome.stderr
    assert list((root / "blocked").iterdir()) == [root / "blocked/serve"]
    for destination in ("../escape.py", "/escape.py", "alias/escape.py"):
        (root / "outside").mkdir(exist_ok=True)
        (root / "inside").mkdir(exist_ok=True)
        alias = root / "inside/alias"
        if not alias.is_symlink():
            alias.symlink_to(root / "outside", target_is_directory=True)
        fixture(root, "unsafe.md", f"```python {{export={destination}}}\nx = 2\n```\n")
        invoke(binary, root, "tangle", "-d", "inside", "unsafe.md", status=2)
        assert not list((root / "outside").iterdir())
    fixture(root, "retry.md", """```text {export=first.txt}
first
```
```text {export=locked/second.txt}
second
```
""")
    locked = root / "retry/locked"
    locked.mkdir(parents=True)
    neighbor = fixture(root, "retry/neighbor.txt", "keep")
    if os.getuid() != 0:
        locked.chmod(0o500)
        try:
            failure = invoke(binary, root, "tangle", "-d", "retry", "retry.md", status=2)
            assert 'completed: ["first.txt"]' in failure.stderr
            assert not (locked / "second.txt").exists()
        finally:
            locked.chmod(0o700)
    fixture(root, "retry/first.txt", "stale")
    invoke(binary, root, "tangle", "-d", "retry", "retry.md")
    assert (root / "retry/first.txt").read_bytes() == b"first\n"
    assert (locked / "second.txt").read_bytes() == b"second\n"
    assert neighbor.read_text() == "keep"
    fixture(root, "cycle.md", "```python {name=a}\n<<b>>\n```\n```python {name=b}\n<<a>>\n```\n```python {export=cycle.py}\n<<a>>\n```\n")
    assert "cycle.py → a → b → a" in invoke(binary, root, "tangle", "cycle.md", status=2).stderr
    fixture(root, "append-origin.md", """```python {name=a}
x = 1
```

```python {append=a}
<<missing>>
```

```python {export=app.py}
<<a>>
```
""")
    outcome = invoke(binary, root, "tangle", "append-origin.md", status=2)
    assert "append-origin.md:6)" in outcome.stderr and "app.py → a → missing" in outcome.stderr
    fixture(root, "append.md", "```python {append=a}\nx = 1\n```\n")
    assert "append before definition" in invoke(binary, root, "tangle", "append.md", status=2).stderr


def execute(binary, root):
    fixture(root, "first.md", """```python {export=lib/helper.py echo=false}
VALUE = 35
```

```python {run echo=false}
from helper import VALUE
x = VALUE + 7
print("first", x)
```

## Heading

```python {run continue echo=false}
print("continuation", x)
raise RuntimeError("expected failure")
```

```python {run continue echo=false}
print("survives", x)
```

```python {run echo=false}
raise RuntimeError("clear this chain")
```

```python {run continue echo=false}
print("cleared" if "x" not in globals() else "leaked")
```

```python {run echo=false}
x = 47
```
""")
    fixture(root, "second.md", """```python {run continue echo=false}
from helper import VALUE
print("new file", VALUE, "x" in globals())
```

```python {run echo=false}
class View:
    def _repr_markdown_(self):
        return "**rich cell**"
View()
```
""")
    fixture(root, "book.yaml", "files: [first.md, second.md]\ncode: {root: lib}\n")
    args = ("render", "book.yaml", "--html", "-o")
    run = invoke(binary, root, *args, "live.html")
    assert "no earlier python block" in run.stderr
    live = (root / "live.html").read_text()
    for text in ("first 42", "continuation 42", "expected failure", "survives 42", "cleared", "new file 35 False", "<strong>rich cell</strong>"):
        assert text in live, text
    assert "leaked" not in live
    cache = root / ".scriptorium/freeze.json"
    old = cache.read_bytes()
    invoke(binary, root, *args, "frozen.html", "--frozen")
    assert (root / "frozen.html").read_bytes() == (root / "live.html").read_bytes()
    assert cache.read_bytes() == old
    invoke(binary, root, *args, "disabled.html", "--no-execute")
    assert "first 42" not in (root / "disabled.html").read_text()
    (root / "first.md").write_text((root / "first.md").read_text().replace("VALUE = 35", "VALUE = 50"))
    invoke(binary, root, *args, "dependency.html")
    assert "survives 57" in (root / "dependency.html").read_text()
    external = fixture(root, "external/stale_import.py", "VALUE = 35\n")
    stamp = 1_700_000_000
    os.utime(external, (stamp, stamp))
    subprocess.run(["python3", "-c",
        "import py_compile,sys; py_compile.compile(sys.argv[1],doraise=True,"
        "invalidation_mode=py_compile.PycInvalidationMode.TIMESTAMP)",str(external)],check=True)
    external.write_text("VALUE = 57\n")
    os.utime(external, (stamp, stamp))
    fixture(root, "same-time.md", """---
execute: {pythonpath: [external]}
---
```python {run echo=false}
from stale_import import VALUE
print("fresh dependency", VALUE)
```
""")
    invoke(binary, root, "render", "same-time.md", "--html", "-o", "same-time.html")
    assert "fresh dependency 57" in (root / "same-time.html").read_text()
    fixture(root, "legacy.md", "```sh {run echo=false}\nprintf live\n```\n")
    key = hashlib.sha256(b"sh -s\0printf live").hexdigest()
    fixture(root, ".scriptorium/freeze.json", json.dumps({key: "legacy value"}))
    invoke(binary, root, "render", "legacy.md", "--html", "-o", "legacy.html", "--frozen")
    assert "legacy value" in (root / "legacy.html").read_text()
    fixture(root, ".scriptorium/freeze.json", json.dumps({key: {"stdout": ["invalid"]}}))
    run = invoke(binary, root, "render", "legacy.md", "--html", "-o", "miss.html", "--frozen")
    assert "legacy.md:1: sh block not run yet" in run.stderr
    fixture(root, "timeout.md", "---\nexecute: {timeout: 0.1}\n---\n```sh {run}\nsleep 5\n```\n")
    run = invoke(binary, root, "render", "timeout.md", "--html", "-o", "unwritten.html", status=2)
    assert "timed out" in run.stderr and not (root / "unwritten.html").exists()


def isolation(binary, root):
    fixture(root, "examples/keep.py", "sentinel")
    fixture(root, "cell.md", """```python {export=examples/keep.py echo=false}
VALUE = 81
```

```other {run echo=false}
from keep import VALUE
from pathlib import Path
print("custom", VALUE, Path.cwd().name)
```
""")
    fixture(root, "run.yaml", """files: [cell.md]
code: {root: examples}
execute:
  cwd: work
  interpreters: {other: [python3, -u, "-"]}
outputs: {examples: {format: tangle}}
""")
    (root / "work").mkdir()
    invoke(binary, root, "render", "run.yaml", "--html", "-o", "isolated.html")
    assert "custom 81 work" in (root / "isolated.html").read_text()
    assert (root / "examples/keep.py").read_text() == "sentinel"
    assert not (root / "work/examples").exists()
    fixture(root, "broken.md", "```python {run echo=false}\nimport nonexistent_stage_module\n```\n")
    invoke(binary, root, "render", "broken.md", "--html", "-o", "broken.html")
    assert "ModuleNotFoundError" in (root / "broken.html").read_text()
    fixture(root, "image.md", """```python {run echo=false caption="View"}
class Image:
    def _repr_svg_(self):
        return '<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"/>'
Image()
```
""")
    invoke(binary, root, "render", "image.md", "--html", "-o", "image.html")
    assets = list((root / "build/img").glob("view-*.svg"))
    assert len(assets) == 1
    assert assets[0].name in (root / "image.html").read_text()
    assets[0].unlink()
    replay = invoke(binary, root, "render", "image.md", "--html", "-o", "missing.html", "--frozen")
    assert "missing or changed generated asset" in replay.stderr
    assert not assets[0].exists()


def frozen_legacy_whitespace(binary, root):
    interpreter = "fixture-interpreter-must-not-run"
    first = "value = 1\n\n\nprint(value)"
    second = "print(value + 1)"
    legacy_first = first.replace("\n\n\n", "\n\n")
    marker = "\nprint('\\x00SCRIPTORIUM_CELL\\x00', end='')\n"
    fixture(root, "legacy-whitespace.md", f"""---
execute:
  interpreters:
    python: [{interpreter}]
---

```python {{run echo=false}}
{first}
```

```python {{run continue echo=false}}
{second}
```
""")
    def key(program):
        return hashlib.sha256(f"{interpreter}\0{program}".encode()).hexdigest()

    cache = {key(legacy_first): "historical first", key(legacy_first + marker + second): "historical continuation"}
    args = ("render", "legacy-whitespace.md", "--html", "-o", "out.html", "--frozen")
    for entries, first_output, second_output in (
        (cache, "historical first", "historical continuation"),
        ({**cache, key(first): "exact first"}, "exact first", "historical continuation"),
        ({k: {"stdout": v, "dependencies": "unknown"} for k, v in cache.items()}, None, None),
        ({**cache, key(first): {"stdout": []}}, None, "historical continuation"),
    ):
        frozen = fixture(root, ".scriptorium/freeze.json", json.dumps(entries))
        before = frozen.read_bytes()
        run = invoke(binary, root, *args)
        document = (root / "out.html").read_text()
        assert ("historical first" in document) == (first_output == "historical first")
        assert ("exact first" in document) == (first_output == "exact first")
        assert ("historical continuation" in document) == (second_output is not None)
        assert ("block not run yet" in run.stderr) == (first_output is None)
        assert frozen.read_bytes() == before


def frozen_legacy_blank_continuation(binary, root):
    interpreter = "fixture-interpreter-must-not-run"
    first = "value = 1\n\n\nprint(value)"
    second = "\n\nprint(value + 1)"
    legacy_first = first.replace("\n\n\n", "\n\n")
    legacy_second = "\nprint(value + 1)"
    marker = "\nprint('\\x00SCRIPTORIUM_CELL\\x00', end='')\n"
    fixture(root, "legacy-blank.md", f"""---
execute:
  interpreters:
    python: [{interpreter}]
---

```python {{run echo=false}}
{first}
```

```python {{run continue echo=false}}
{second}
```
""")

    def key(program):
        return hashlib.sha256(f"{interpreter}\0{program}".encode()).hexdigest()

    legacy = {
        key(legacy_first): "historical first",
        key(legacy_first + marker + legacy_second): "historical continuation",
    }
    exact = {
        key(first): "exact first",
        key(first + marker + second): "exact continuation",
    }
    args = ("render", "legacy-blank.md", "--html", "-o", "out.html", "--frozen")
    for entries, first_output, second_output, misses in (
        (legacy, "historical first", "historical continuation", 0),
        ({**legacy, **exact}, "exact first", "exact continuation", 0),
        ({key(legacy_first): "historical first",
          key(legacy_first + marker + legacy_second): {
              "stdout": "historical continuation", "dependencies": "unknown"}},
         "historical first", None, 1),
        ({k: {"stdout": v, "dependencies": "unknown"} for k, v in legacy.items()},
         None, None, 2),
    ):
        frozen = fixture(root, ".scriptorium/freeze.json", json.dumps(entries))
        before = frozen.read_bytes()
        run = invoke(binary, root, *args)
        document = (root / "out.html").read_text()
        assert ("historical first" in document) == (first_output == "historical first")
        assert ("exact first" in document) == (first_output == "exact first")
        assert ("exact continuation" in document) == (second_output == "exact continuation")
        assert ("historical continuation" in document) == (
            second_output == "historical continuation")
        assert run.stderr.count("block not run yet") == misses
        assert frozen.read_bytes() == before
    fixture(root, "legacy-blank.md", (root / "legacy-blank.md").read_text().replace(
        "value = 1", "value = 2"))
    frozen = fixture(root, ".scriptorium/freeze.json", json.dumps(legacy))
    before = frozen.read_bytes()
    run = invoke(binary, root, *args)
    document = (root / "out.html").read_text()
    assert "historical first" not in document and "historical continuation" not in document
    assert run.stderr.count("block not run yet") == 2
    assert frozen.read_bytes() == before


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--oracle", type=lambda p: Path(p).resolve())
    args = parser.parse_args()
    checks = (
        tangle, tangle_drift, invalid, checkpoint_boundaries, checkpoint_descriptions,
        checkpoint_arguments, execute, isolation, frozen_legacy_whitespace,
        frozen_legacy_blank_continuation,
    )
    for check in checks:
        with tempfile.TemporaryDirectory() as directory:
            check(args.binary.resolve(), Path(directory))
    with tempfile.TemporaryDirectory() as directory:
        render_status(args.binary.resolve(), Path(directory), args.oracle)
    print(f"{len(checks) + 1} CLI regression groups passed")


if __name__ == "__main__":
    main()
