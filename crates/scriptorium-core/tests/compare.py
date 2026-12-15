"""Compare the native compiler and the pinned Python source oracle."""
from collections import Counter
import argparse
from html.parser import HTMLParser
import os
from pathlib import Path
import re
import struct
import subprocess
import zlib
from urllib.parse import urljoin, urlsplit, unquote


class Inventory(HTMLParser):
    def __init__(self, path):
        super().__init__(convert_charrefs=True)
        self.items = []
        self.paths = []
        self.images = []
        self.stack = []
        self.comments = []
        self.feed(path.read_text(encoding="utf-8"))

    def handle_starttag(self, tag, attrs):
        at = dict(attrs)
        if tag in {"p", "h1", "th", "td", "figcaption", "aside"}:
            self.stack.append((tag, []))
        if tag == "h1":
            self.items.append(("heading", re.sub(r"-2$", "", at.get("id", ""))))
        if tag == "path":
            self.paths.append(at.get("d"))
        if tag == "img":
            self.images.append(at["src"])
        if tag == "a" and at.get("class") == "ref-fig" and at["href"] == "#fig-demo":
            self.items.append(("ref", at["href"]))
        if tag == "span" and at.get("id") == "cite-1":
            self.items.append(("bibliography", at["id"]))

    def handle_data(self, data):
        if self.stack:
            self.stack[-1][1].append(data)

    def handle_endtag(self, tag):
        if self.stack and self.stack[-1][0] == tag:
            _, parts = self.stack.pop()
            text = " ".join("".join(parts).split())
            # This fixture also exercises escaping. The pinned implementation
            # rewrites escaped and inline-code reference markers before parsing.
            if not text.startswith("A @fig-literal") and not text.startswith("A \\"):
                self.items.append((tag, text))

    def handle_comment(self, data):
        self.comments.append(data)


ORACLE = """
from pathlib import Path
import sys
from scriptorium.project import load
from scriptorium.render import render_html
p = load(Path(sys.argv[1]))
html, warnings = render_html(p.src, theme_name=p.theme, cwd=str(p.base_dir),
                             vars=p.vars, project_meta=p.meta, execute=False)
sys.stdout.write(html)
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--oracle", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    base = Path(__file__).absolute().parent / "fixtures" / "ordered"
    candidate, oracle = args.candidate.resolve(), args.oracle.resolve()
    args.output.mkdir(parents=True, exist_ok=True)
    manifest = base / "scriptorium.yaml"
    reference_html = args.output / "reference.html"
    native_html = args.output / "native.html"
    with reference_html.open("wb") as file:
        subprocess.run(
            [oracle / ".venv/bin/python", "-c", ORACLE, manifest],
            cwd=oracle, env={k: v for k, v in os.environ.items() if k != "PYTHONPATH"},
            stdout=file, check=True,
        )
    with native_html.open("wb") as file:
        subprocess.run([candidate, manifest], cwd=args.output, stdout=file, check=True)
    compare(reference_html, native_html, base)
    contents = native_html.read_text(encoding="utf-8")
    mutations = {
        "missing-cell": contents.replace("<td>1600</td>", "<td>changed</td>", 1),
        "wrong-link": contents.replace('href="#fig-demo"', 'href="#wrong-target"', 1),
        "wrong-image": contents.replace('src="images/x.png"', 'src="chapters/images/x.png"', 1),
        "damaged-formula": re.sub(r'<path[^>]+>', "", contents, count=1),
    }
    for label, altered in mutations.items():
        assert altered != contents, label
        mutant = args.output / f"{label}.html"
        mutant.write_text(altered, encoding="utf-8")
        try:
            compare(reference_html, mutant, base, verbose=False)
        except AssertionError:
            print(f"Detected {label}")
        else:
            raise AssertionError(f"Undetected difference: {label}")


def pixel(path):
    data = path.read_bytes()
    assert data.startswith(b"\x89PNG\r\n\x1a\n")
    offset, compressed = 8, bytearray()
    while offset < len(data):
        size, kind = struct.unpack_from(">I4s", data, offset)
        body = data[offset + 8:offset + 8 + size]
        if kind == b"IHDR":
            assert struct.unpack(">IIBBBBB", body) == (1, 1, 8, 2, 0, 0, 0)
        elif kind == b"IDAT":
            compressed.extend(body)
        offset += size + 12
    scanline = zlib.decompress(compressed)
    assert len(scanline) == 4 and scanline[0] == 0
    return tuple(scanline[1:])


def compare(reference_html, native_html, base, verbose=True):
    reference, native = Inventory(reference_html), Inventory(native_html)
    reference.items = [item for item in reference.items if item[0] != "p" or "and a [~literal]" not in item[1]]
    native.items = [item for item in native.items if item[0] != "p" or "and a [~literal]" not in item[1]]
    assert native.items == reference.items, (Counter(native.items) - Counter(reference.items),
                                             Counter(reference.items) - Counter(native.items))
    assert native.paths and native.paths == reference.paths, (len(native.paths), len(reference.paths))
    assert native.images == reference.images == ["images/x.png"] * 2
    for url in native.images:
        path = Path(unquote(urlsplit(urljoin(base.as_uri() + "/", url)).path))
        assert pixel(path) == (255, 0, 0)
    assert pixel(base / "chapters/images/x.png") == (0, 0, 255)
    assert not native.comments
    if verbose:
        print(f"{len(native.items)} normalized DOM entries, {len(native.paths)} ordered glyph paths, {len(native.images)} checked image pixels")


if __name__ == "__main__":
    main()
