"""One native binary exercises synthetic frozen renders, exports and PDF links."""

from copy import deepcopy
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from pypdf import PdfReader


def check(ok, detail):
    if not ok:
        raise AssertionError(detail)


def allowed(report):
    return report["version"] == 1 and report["success"] and report["releasable"] and all(
        d["severity"] == "info" and d["code"] in {"source_only", "print_css_fallback"}
        for d in report["diagnostics"]
    )


def exercise(binary, root):
    def run(*args, expected=0):
        proc = subprocess.run([binary, *args], cwd=root, capture_output=True, timeout=60)
        check(proc.returncode == expected, (args, proc.returncode, proc.stderr))

    def render(status, policy=None, live=False):
        path = root / "report.json"
        path.unlink(missing_ok=True)
        args = [] if live else ["--frozen"]
        if policy is not None:
            (root / "policy.json").write_text(json.dumps({"version": 1, "cells": [policy]}))
            args.extend(["--freeze-policy", "policy.json"])
        run("render", "cell.md", "--html", "--source-map", path, *args)
        report = json.loads(path.read_bytes())
        cell, = report["outputs"][0]["freeze"]
        check(cell["status"] == status, report)
        check(allowed(report) == (status in {"source_only", "verified"}), report)
        if status != "verified":
            check(status in [d["code"] for d in report["diagnostics"]], report)
        print(f"PASS exit=0 {status} releasable={allowed(report)}")
        return cell, report

    source = root / "cell.md"
    cache = root / ".scriptorium/freeze.json"
    source.write_text('''```python {run echo=false}
from pathlib import Path
Path("marker").touch()
print("REPLAY_TOKEN")
```
''')
    cell, _ = render("live", live=True)
    (root / "marker").unlink()
    raw = cache.read_bytes()
    render("unverified_dependencies")
    policy = {k: cell[k] for k in ("fingerprint", "result_sha256")}
    for field in ("dependencies", "inputs", "outputs"):
        (root / field).write_bytes(b"fixture")
        policy[field] = {field: sha256(b"fixture").hexdigest()}
    _, report = render("verified", policy)
    report["diagnostics"].append({"severity": "info", "code": "future_code"})
    check(not allowed(report), report)
    for field in ("dependencies", "inputs", "outputs"):
        (root / field).write_bytes(b"changed")
        render("unverified_dependencies", policy)
        (root / field).write_bytes(b"fixture")
    for key in ("program_sha256", "chain_sha256", "interpreter", "parameters_sha256", "input_sha256"):
        broken = deepcopy(policy)
        broken["fingerprint"][key] = "changed"
        render("fingerprint_mismatch", broken)
    data = json.loads(raw)
    result, = data.values()
    result["stdout"] = "changed"
    cache.write_text(json.dumps(data))
    render("fingerprint_mismatch", policy)
    result["stdout"] = ""
    cache.write_text(json.dumps(data))
    render("empty_result", policy)
    cache.unlink()
    render("missing_result", policy)
    exception = {"source_only": "The reader runs the example.", "identity": cell["fingerprint"]["identity"]}
    render("source_only", exception)
    html = (root / "cell.html").read_text()
    check("REPLAY_TOKEN" in html and "omits this result" in html, html[-500:])
    source.write_text(source.read_text().replace("REPLAY_TOKEN", "changed"))
    render("invalid_exception", exception)
    check(not (root / "marker").exists(), "Frozen replay executed a program.")
    source.write_text("```python {run}\nraise ValueError('failure')\n```\n")
    render("execution_failed", live=True)
    render("execution_failed")
    navigation(run, root)


def navigation(run, root):
    (root / "project.yaml").write_text("theme: book\nfiles: [one.md, two.md]\n")
    (root / "one.md").write_text("::: toc\n:::\n\n\\newpage\n\n# Repeated\n\nFirst.\n")
    (root / "two.md").write_text("\\newpage\n\n# Repeated\n\nSecond.\n")
    run("render", "project.yaml", "--frozen", "--source-map", "print.json")
    report = json.loads((root / "print.json").read_bytes())
    check(allowed(report), report)
    pdf = PdfReader(root / "book.pdf")
    ids = [p.indirect_reference.idnum for p in pdf.pages]
    pages = [pdf.get_destination_page_number(pdf.named_destinations[n]) for n in ("repeated", "repeated-2")]
    links = [ids.index(a.get_object()["/A"]["/D"][0].idnum) for a in pdf.pages[0]["/Annots"]]
    check(pages[0] < pages[1] and list(dict.fromkeys(links)) == pages, (links, pages))
    for page, marker in zip(pages, ("First.", "Second.")):
        check(marker in pdf.pages[page].extract_text(), marker)
    print("PASS repeated TOC destinations", pages)
    (root / "unicode.md").write_text("# Capítulo de la tormenta\n\nStorm.\n", encoding="utf-8")
    run("render", "unicode.md", "--frozen")
    pdf = PdfReader(root / "unicode.pdf")
    target = pdf.named_destinations.get("capítulo-de-la-tormenta")
    check(target is not None and pdf.get_destination_page_number(target) == 0,
          list(pdf.named_destinations))
    print("PASS Unicode PDF destination")
    source = root / "cell.md"
    source.write_text("```python {export=hello.py}\nprint(42)\n```\n")
    run("tangle", "cell.md")
    check((root / "hello.py").read_bytes() == b"print(42)\n", "export bytes")
    source.write_text("```python {export=../outside/bad.py}\nprint(42)\n```\n")
    run("tangle", "cell.md", expected=2)
    check(not (root.parent / "outside").exists(), "export escaped")
    print("PASS export bytes and confinement")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp) / "project"
        root.mkdir()
        exercise(Path(sys.argv[1]).resolve(strict=True), root)
