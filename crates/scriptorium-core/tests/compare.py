"""Compare the native compiler and the pinned Python source oracle."""
import argparse
from itertools import zip_longest
from html.parser import HTMLParser
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tempfile
import zlib
from urllib.parse import urljoin, urlsplit, unquote


class Inventory(HTMLParser):
    def __init__(self, html):
        super().__init__(convert_charrefs=True)
        self.items = []
        self.images = []
        self.paths = []
        self.glyphs = []
        self.body = False
        self.code = False
        self.svg_depth = 0
        self.feed(html)
        self.close()

    def handle_starttag(self, tag, attrs):
        at = dict(attrs)
        if tag == "body":
            self.body = True
        if not self.body:
            return
        if tag == "svg":
            if not self.svg_depth:
                self.items.append(("formula",))
                self.svg_ids = {}
                self.svg_targets = []
            self.svg_depth += 1
        if self.svg_depth:
            if "id" in at:
                self.svg_ids["#" + at["id"]] = at.get("d")
            if tag == "path":
                self.paths.append(at["d"])
            if tag == "use":
                target = at["xlink:href"]
                self.svg_targets.append((target, at["data-c"]))
            return
        if tag == "img":
            self.images.append(at["src"])
        if tag == "code":
            self.code = True
        self.items.append(("start", tag, sorted(attrs)))

    def handle_endtag(self, tag):
        if not self.body:
            return
        if self.svg_depth:
            if tag == "svg":
                self.svg_depth -= 1
                if not self.svg_depth:
                    assert all(
                        target in self.svg_ids and self.svg_ids[target]
                        for target, _ in self.svg_targets
                    ), "formula target mismatch"
                    self.glyphs.extend(
                        (glyph, self.svg_ids[target]) for target, glyph in self.svg_targets
                    )
            return
        self.items.append(("end", tag))
        if tag == "body":
            self.body = False
        if tag == "code":
            self.code = False

    def handle_data(self, data):
        if self.body and not self.svg_depth:
            if not self.code and not data.strip() and "\n" in data:
                return
            self.items.append(("text", data if self.code else re.sub(r"\s+", " ", data)))

    def handle_comment(self, data):
        if self.body:
            self.items.append(("comment", data))


ESCAPED_REFERENCE = (
    '&lt;a class=&quot;ref-fig&quot; href=&quot;#fig-literal&quot;&gt;</a>'
)
LITERAL_TEXT = "A @fig-literal and a [~literal]. A code span with "
LITERAL_LINK = '<a class="ref-fig" href="#fig-literal"></a>'
LITERAL_CODE = '<code>@fig-literal</code>'
LITERAL_PARAGRAPH = f"<p>{LITERAL_TEXT}{LITERAL_LINK}: {LITERAL_CODE}.</p>"
HEADING = '<h1 id="methods">Methods</h1>'
TOC_ENTRY = (
    '<a class="toc-entry toc-l1" href="#methods">'
    '<span class="toc-txt">Methods</span><span class="toc-lead"></span>'
    '<span class="toc-pg" data-ref="#methods"></span></a>'
)


def expected_html(html, base):
    source = (base / "chapters/example.md").read_text(encoding="utf-8")
    assert re.search(r"^# Methods$", source, re.M)
    assert r"A \@fig-literal and a \[~literal]. A code span with @fig-literal: `@fig-literal`." in source
    # The pinned preprocessor rewrites the escaped marker before Markdown.
    # Repair exactly the malformed marker at its two authored positions.
    prefix = f"<p>A {ESCAPED_REFERENCE} and a [~literal]. A code span with "
    assert html.count(prefix) == 2, "pinned escaped-marker shape changed"
    html = html.replace(prefix, f"<p>{LITERAL_TEXT}")
    # Pinned print HTML duplicates the heading and TOC target. Its docs
    # page allocator assigns methods-2 to the second occurrence.
    for entry in (HEADING, TOC_ENTRY):
        assert html.count(entry) == 2, "pinned repeated-heading shape changed"
        before, second, after = html.rpartition(entry)
        html = before + second.replace('methods"', 'methods-2"') + after
    # Preserve the native no-wrap span around inline math punctuation.
    formula = r'(<p>An inline )(<svg .*?</svg>)(, followed by punctuation\.</p>)'
    html, count = re.subn(
        formula,
        lambda m: m[1] + '<span style="white-space:nowrap">' + m[2] + ',</span>' + m[3][1:],
        html,
    )
    assert count == 2, "pinned inline-math punctuation shape changed"
    return html


ORACLE = """
from pathlib import Path
import sys
from scriptorium.project import load
from scriptorium.docs import pages
from scriptorium.render import prepare, render_html
p = load(Path(sys.argv[1]))
html, warnings = render_html(p.src, theme_name=p.theme, cwd=str(p.base_dir),
                             vars=p.vars, project_meta=p.meta, execute=False)
prepared = prepare(p.src, theme_name=p.theme, cwd=str(p.base_dir), vars=p.vars,
                   project_meta=p.meta, execute=False, for_screen=True, site_html=True)
docs, _ = pages(prepared.units)
assert [(page.slug, page.title) for page in docs] == [
    ("index", ""), ("chap-start", "Introduction"), ("methods", "Methods"),
    ("methods-2", "Methods"),
], [(page.slug, page.title) for page in docs]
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
    mutations = [
        ("loss-after-marker", "A code span with", "REPLACED PROSE", "body mismatch"),
        ("delete-paragraph", LITERAL_PARAGRAPH, "", "body mismatch"),
        ("insert-paragraph", "</body>", "<p>New unrelated content and a [~literal]</p></body>", "body mismatch"),
        ("duplicate-id", 'id="methods-2"', 'id="methods"', "body mismatch"),
        ("tamper-original-id", 'id="chap-start"', 'id="chap-start-2"', "body mismatch"),
        ("duplicate-toc-target", 'href="#methods-2"', 'href="#methods"', "body mismatch"),
        ("wrong-toc-page-counter", 'data-ref="#methods-2"', 'data-ref="#methods"', "body mismatch"),
        ("alter-inline-code", LITERAL_CODE, "<code>other</code>", "body mismatch"),
        ("alter-marker-link", LITERAL_LINK, "", "body mismatch"),
        ("inject-marker-tag", "A @fig-literal", "A <em>@fig-literal</em>", "body mismatch"),
        ("missing-cell", "<td>1600</td>", "<td>changed</td>", "body mismatch"),
        ("wrong-link", 'href="#fig-demo"', 'href="#wrong-target"', "body mismatch"),
        ("wrong-image", 'src="images/x.png"', 'src="chapters/images/x.png"', "image URL mismatch"),
    ]
    first_path = re.search(r'<path[^>]+>', contents)[0]
    mutations.append(("damaged-formula", first_path, "", "formula target mismatch"))
    for label, original, replacement, expected in mutations:
        assert original in contents and original != replacement, label
        altered = contents.replace(original, replacement, 1)
        assert altered != contents, label
        mutant = args.output / f"{label}.html"
        mutant.write_text(altered, encoding="utf-8")
        try:
            compare(reference_html, mutant, base, verbose=False)
        except AssertionError as error:
            assert str(error).startswith(expected), (label, error)
            print(f"Detected {label}: {error}")
        else:
            raise AssertionError(f"Undetected difference: {label}")
    compare(reference_html, native_html, base)
    check_asset_roots(candidate, args.output.resolve(), base)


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


def check_asset_roots(candidate, output, fixtures):
    # Run the real core example from a directory outside both input roots.
    with tempfile.TemporaryDirectory(dir=output) as temp:
        root = Path(temp)
        project = root / "project"
        chapter = project / "chapters/a.md"
        manifest = project / "scriptorium.yaml"
        manifest.parent.mkdir()
        chapter.parent.mkdir()
        manifest.write_text("files: [chapters/a.md]\n", encoding="utf-8")
        chapter.write_text("![Pixel](images/x.png)\n", encoding="utf-8")
        red = fixtures / "images/x.png"
        blue = fixtures / "chapters/images/x.png"

        def run(source):
            return subprocess.run([candidate, source], cwd=root, capture_output=True, text=True)

        def verify(source, expected):
            completed = run(source)
            completed.check_returncode()
            images = Inventory(completed.stdout).images
            assert images == ["images/x.png"], images
            url = urljoin(source.parent.as_uri() + "/", images[0])
            assert pixel(Path(unquote(urlsplit(url).path))) == expected

        for source, other, first, second in (
            (manifest, chapter, red, blue),
            (chapter, manifest, blue, red),
        ):
            selected = source.parent / "images/x.png"
            shadow = other.parent / "images/x.png"
            selected.parent.mkdir(exist_ok=True)
            shadow.parent.mkdir(exist_ok=True)
            shutil.copyfile(first, selected)
            shutil.copyfile(second, shadow)
            verify(source, pixel(first))
            shutil.copyfile(first, shadow)
            verify(source, pixel(first))
            shutil.copyfile(second, selected)
            verify(source, pixel(second))
            selected.unlink()
            result = run(source)
            assert result.returncode != 0 and not result.stdout, result
            assert 'missing asset' in result.stderr and str(source.parent) in result.stderr
            verify(other, pixel(first))
            print(f"{source.suffix} asset root: selected, shadowed, changed and missing pixels checked")


def compare(reference_html, native_html, base, verbose=True):
    reference = Inventory(expected_html(reference_html.read_text(encoding="utf-8"), base))
    native = Inventory(native_html.read_text(encoding="utf-8"))
    assert native.images == reference.images == ["images/x.png"] * 2, "image URL mismatch"
    assert native.paths and native.paths == reference.paths, "formula path mismatch"
    assert native.glyphs and native.glyphs == reference.glyphs, "formula glyph mismatch"
    for index, (actual, expected) in enumerate(zip_longest(native.items, reference.items)):
        assert actual == expected, f"body mismatch at {index}: {actual!r} != {expected!r}"
    for url in native.images:
        path = Path(unquote(urlsplit(urljoin(base.as_uri() + "/", url)).path))
        assert pixel(path) == (255, 0, 0)
    assert pixel(base / "chapters/images/x.png") == (0, 0, 255)
    if verbose:
        print(f"{len(native.items)} normalized DOM entries, {len(native.paths)} ordered glyph paths, {len(native.images)} checked image pixels")


if __name__ == "__main__":
    main()
