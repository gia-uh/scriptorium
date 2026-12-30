"""The only argument is the native CLI. All fixtures live in a temporary directory."""

from copy import deepcopy
from hashlib import sha256
from html.parser import HTMLParser
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile


def digest(path):
    return sha256(path.read_bytes()).hexdigest()


def check(condition, detail):
    if not condition:
        raise AssertionError(detail)


class Markers(HTMLParser):
    def __init__(self, markup):
        super().__init__()
        self.ids = []
        self.anchors = {}
        self.feed(markup.decode())
        self.close()

    def handle_starttag(self, tag, attrs):
        for key, value in attrs:
            if key == "data-source-id":
                self.ids.append(int(value))
                if "id" in dict(attrs):
                    self.anchors[dict(attrs)["id"]] = int(value)


def verify(report, root, paths, passages):
    check(report["version"] == 1 and report["success"], report)
    check(report["input_sha256"] == digest(root / "project.yaml"), report)
    expected = []
    for occurrence, path in enumerate(paths):
        file = root / path
        raw = file.read_bytes()
        identity = dict(path=path, occurrence=occurrence, sha256=digest(file))
        check(report["sources"][occurrence] == identity, identity)
        cursor = 0
        for passage in passages:
            encoded = passage.encode()
            start = raw.index(encoded, cursor)
            cursor = start + len(encoded)
            expected.append(dict(identity, start=start, end=cursor))
    blocks = report["outputs"][0]["blocks"]
    actual = [b["source"] for b in blocks if not b["generated"]]
    check(actual == expected, (actual, expected))
    check(any(b["generated"] for b in blocks), blocks)
    for block in blocks:
        check(block["generated"] == (block["source"] is None), block)
    return blocks


def exercise(binary, root):
    def run(*args, success=True):
        result = subprocess.run([binary, *args], cwd=root, capture_output=True, text=True)
        check((result.returncode == 0) == success, (args, result.returncode, result.stderr))
        return result

    paths = ["one.md", "sub/two.md", "one.md"]
    passages = ["# Same {#chap-a}", "🦊 café {{word}}\r\n再见 [@ref]", "See @chap-a.", "See @chap-a."]
    raw = "---\r\ntitle: Ignored\r\n---\r\n\r\n  " + "\r\n\r\n".join(passages) + "\r\n"
    (root / "sub").mkdir()
    for path in paths:
        (root / path).write_bytes(raw.encode())
    (root / "project.yaml").write_text(
        "files: [one.md, sub/two.md, one.md]\nvars: {word: expanded}\n"
        "bibliography: {ref: A generated entry.}\n"
        "outputs:\n  reader: {format: html, dir: reader}\n  manual: {format: docs, dir: manual}\n"
    )
    command = ["render", "project.yaml", "--html", "--no-execute", "-o", "out.html"]
    plain = run(*command)
    output = root / "out.html"
    before = output.read_bytes()
    mapped = run(*command, "--source-map", "map.json")
    report = json.loads((root / "map.json").read_bytes())
    blocks = verify(report, root, paths, passages)
    markup = output.read_bytes()
    check(b"expanded" in markup and b'#chap-a"' in markup and b"cite-1" in markup, markup[-1200:])
    ids = Markers(markup).ids
    check(ids == list(range(len(blocks))) == [b["id"] for b in blocks], ids)
    check(re.sub(rb' data-source-id="\d+"', b"", markup) == before, "HTML drift")
    check((mapped.stdout, mapped.stderr) == (plain.stdout, plain.stderr), "CLI drift")
    for key, value in [("start", blocks[1]["source"]["start"] + 1), ("path", paths[1])]:
        broken = deepcopy(report)
        broken["outputs"][0]["blocks"][1]["source"][key] = value
        try:
            verify(broken, root, paths, passages)
        except AssertionError:
            continue
        raise AssertionError(f"Undetected {key} mutation")
    run("build", "project.yaml", "--source-map=site.json", "--no-execute")
    site = json.loads((root / "site.json").read_bytes())
    check([o["name"] for o in site["outputs"]] == ["reader", "manual"], site)
    for edition in site["outputs"]:
        html = b"".join(p.read_bytes() for p in (root / edition["name"]).rglob("*.html"))
        found = sorted(Markers(html).ids)
        check(found and found == [b["id"] for b in edition["blocks"]], (edition, found))
    (root / "part.md").write_bytes(b"# Part {.part}\n\n# Chapter\n\nBody.")
    run("render", "part.md", "--format", "docs", "--source-map", "part.json")
    parts = json.loads((root / "part.json").read_bytes())["outputs"][0]["blocks"]
    pages = Markers(b"".join(p.read_bytes() for p in (root / "part").glob("*.html")))
    check(sorted(pages.ids) == [b["id"] for b in parts], (pages.ids, parts))
    check(pages.anchors.get("part") == parts[0]["id"] and parts[0]["source"]["end"] == 14, parts)

    (root / "inline.md").write_bytes(b'<span DATA-source-id=1>Intro</span>\n\nBody.')
    inline = ["render", "inline.md", "--html"]
    run(*inline)
    original = (root / "inline.html").read_bytes()
    check(Markers(original).ids == [1], original[-500:])
    run(*inline, "--source-map", "inline.json", success=False)
    conflict = json.loads((root / "inline.json").read_bytes())
    check(not conflict["success"] and not conflict["outputs"], conflict)
    check(any(d["code"] == "render_error" and "data-source-id" in d["message"]
              for d in conflict["diagnostics"]), conflict)
    check((root / "inline.html").read_bytes() == original, "Failed render replaced ordinary HTML")

    (root / "code.md").write_bytes('    café\n    bar\n\nTail.'.encode())
    run("render", "code.md", "--html", "--source-map", "code.json")
    code = json.loads((root / "code.json").read_bytes())["outputs"][0]["blocks"]
    check(Markers((root / "code.html").read_bytes()).ids == [b["id"] for b in code], code)
    check([(b["source"]["start"], b["source"]["end"]) for b in code] == [(0, 17), (19, 24)], code)

    (root / "bad.md").write_text("![Missing](absent.png)\n")
    run("render", "bad.md", "--html", "--source-map", "bad.json", success=False)
    error = json.loads((root / "bad.json").read_bytes())
    check(not error["success"] and error["diagnostics"][0]["code"] == "missing_asset", error)
    (root / "single.md").write_bytes("Été".encode())
    run("render", "single.md", "--source-map", "print.json", "--no-execute")
    printed = json.loads((root / "print.json").read_bytes())["outputs"][0]
    check(printed["format"] == "pdf" and printed["blocks"][0]["source"]["end"] == 5, printed)
    check((root / "single.pdf").read_bytes().startswith(b"%PDF-"), printed)
    print("1 part anchor, 1 reserved attribute rejected, 1 indented UTF-8 range")
    print(f"CLI SHA256 {digest(binary)}")
    print(f"{len(paths)} occurrences, {len(blocks)} blocks, 4 formats, 2 rejected mutations, 1 missing asset")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        exercise(Path(sys.argv[1]).resolve(strict=True), Path(directory))
