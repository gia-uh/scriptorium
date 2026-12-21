"""Inspect PDFs emitted by the standalone consumer with Poppler."""

import json
import os
import re
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile
import zlib
from xml.etree import ElementTree

import pymupdf


def png(pixel):
    def chunk(tag, data):
        return (
            struct.pack(">I", len(data)) + tag + data
            + struct.pack(">I", zlib.crc32(tag + data))
        )

    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">2I5B", 2, 2, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress((b"\x00" + bytes(pixel) * 2) * 2))
        + chunk(b"IEND", b"")
    )


def capture(*args, cwd=None):
    return subprocess.check_output(args, cwd=cwd)


def inspect(pdf, text_color, geometry):
    text = capture("pdftotext", pdf, "-").decode()
    assert "External fixture text" in text, text
    fonts = capture("pdffonts", pdf).decode().splitlines()
    face, = [line for line in fonts if "+DejaVuSansMono " in line]
    assert face.split()[-5:-2] == ["yes", "yes", "yes"], face
    assert "LiberationSerif" not in "\n".join(fonts)
    info = capture("pdfinfo", pdf).decode()
    match = re.search(r"^Page size:\s+([\d.]+) x ([\d.]+) pts", info, re.MULTILINE)
    assert match, info
    size = tuple(map(float, match.groups()))
    assert all(abs(actual - expected) < 0.02 for actual, expected in zip(size, geometry)), (size, geometry)
    assert "target" in capture("pdfinfo", "-dests", pdf).decode()
    pixels = capture("pdftoppm", "-r", "96", "-singlefile", pdf)
    magic, size, maximum, rgb = pixels.split(b"\n", 3)
    assert magic == b"P6" and maximum == b"255"
    width, height = map(int, size.split())
    assert len(rgb) == width * height * 3

    def count(color):
        return sum(rgb[i:i + 3] == color for i in range(0, len(rgb), 3))

    assert count(bytes((24, 200, 80))) > 500, "stylesheet-relative green image"
    assert count(bytes((200, 24, 80))) == 0, "document-relative decoy image"
    assert count(text_color) > 10, "foreground color"


def contents_link(document):
    link, = [link for link in document[0].get_links()
             if document.xref_get_key(link["xref"], "Contents")[1] == "Contents entry"]
    return link


def inspect_contents_destination(pdf):
    with pymupdf.open(pdf) as document:
        link = contents_link(document)
        target = document.resolve_names()["target"]
        assert link["page"] == target["page"], "Contents entry destination page"
        assert abs(link["to"].x - target["to"][0]) < 0.02, "Contents entry destination x"
        y = document[target["page"]].rect.height - target["to"][1]
        assert abs(link["to"].y - y) < 0.02, "Contents entry destination y"


def reject_redirected_contents(pdf, work):
    for field in ("page", "x", "y"):
        wrong = work / f"wrong-{field}.pdf"
        with pymupdf.open(pdf) as document:
            link = contents_link(document)
            target = document.resolve_names()["target"]
            page = 3 if field == "page" else target["page"]
            x, y = target["to"]
            x += 12 if field == "x" else 0
            y -= 12 if field == "y" else 0
            key = "Dest" if document.xref_get_key(link["xref"], "Dest")[0] != "null" else "A/D"
            document.xref_set_key(link["xref"], key,
                                  f"[{document.page_xref(page)} 0 R /XYZ {x} {y} null]")
            document.save(wrong)
        try:
            inspect_contents_destination(wrong)
        except AssertionError as error:
            assert str(error) == f"Contents entry destination {field}", error
        else:
            raise AssertionError(f"Accepted wrong Contents entry destination {field}")


def inspect_print_probe(pdf):
    layout = capture("pdftotext", "-layout", pdf, "-").decode()
    pages = [page for page in layout.split("\f") if page.strip()]
    assert len(pages) == 4, layout
    assert all(page.count("Running header") == 1 for page in pages), layout
    assert "Page note text" in pages[0] and "Contents entry" in pages[0], layout
    assert "Fixed slide position" in pages[1], layout
    assert all("Table header" in page for page in pages[2:]), layout
    assert all(layout.count(f"Row {row:02d}") == 1 for row in range(1, 10)), layout
    inspect_contents_destination(pdf)
    assert "https://example.com/" in capture("pdfinfo", "-url", pdf).decode()

    tree = ElementTree.fromstring(capture("pdftotext", "-bbox", pdf, "-"))
    for page in tree.findall(".//{*}page"):
        words = page.findall("{*}word")
        running = [word for word in words if word.text == "Running"]
        assert len(running) == 1
        left, top, bottom = (
            float(running[0].attrib[key]) for key in ("xMin", "yMin", "yMax")
        )
        assert 0 <= top < bottom <= 18
        assert words[:2] == [running[0], words[1]] and words[1].text == "header"
        assert abs((left + float(words[1].attrib["xMax"])) / 2 - 112.5) < 0.1
        assert all(float(word.attrib["yMin"]) >= bottom for word in words[2:])
        for word in words:
            if word.text == "Fixed":
                assert abs(float(word.attrib["xMin"]) - 48) < 0.1
                assert 91 < float(word.attrib["yMin"]) < 94

    pixels = capture("pdftoppm", "-r", "96", "-f", "2", "-l", "2", "-singlefile", pdf)
    magic, size, maximum, rgb = pixels.split(b"\n", 3)
    assert (magic, size, maximum) == (b"P6", b"300 240", b"255")
    assert len(rgb) == 300 * 240 * 3

    def bounds(color):
        points = [(i % 300, i // 300) for i in range(300 * 240)
                  if rgb[i * 3:i * 3 + 3] == color]
        assert points, color
        columns, rows = zip(*points)
        return min(columns), max(columns), min(rows), max(rows)

    left = bounds(bytes((255, 0, 0)))
    right = bounds(bytes((0, 0, 255)))
    marker = bounds(bytes((0, 128, 0)))
    assert 36 <= left[0] <= 37 and 262 <= marker[1] < 264, (left, marker)
    assert left[1] < right[0] < right[1] < marker[0], (left, right, marker)
    assert 21 <= left[3] - left[2] <= 23 and left[2:] == right[2:], (left, right)
    assert abs((marker[1] - marker[0]) - (marker[3] - marker[2])) <= 1, marker


def main():
    manifest = Path(__file__).with_name("Cargo.toml").resolve()
    cargo = os.environ.get("CARGO", "cargo")
    subprocess.run([cargo, "build", "--locked"], cwd=manifest.parent, check=True)
    metadata = json.loads(capture(
        cargo, "metadata", "--locked", "--no-deps", "--format-version", "1",
        cwd=manifest.parent,
    ))
    binary = Path(metadata["target_directory"]) / "debug/scriptorium-pdf-consumer"
    with tempfile.TemporaryDirectory() as work:
        work = Path(work)
        root = work / "staged"
        cwd = work / "other-directory"
        cwd.mkdir()
        font_dir = Path("/usr/share/fonts/truetype")
        decoy = next(font_dir.glob("liberation*/LiberationSerif-Regular.ttf"))
        for base, color, font in (
            ("styles", (24, 200, 80), font_dir / "dejavu/DejaVuSansMono.ttf"),
            ("pages", (200, 24, 80), decoy),
        ):
            (root / base / "art").mkdir(parents=True)
            (root / base / "fonts").mkdir()
            (root / base / "art/mark.png").write_bytes(png(color))
            shutil.copyfile(font, root / base / "fonts/test.ttf")

        def run(mode):
            pdf = work / f"{mode}.pdf"
            subprocess.run(
                [binary, root, pdf, mode],
                cwd=cwd, check=True,
            )
            return pdf

        inspect(run("explicit"), bytes((255, 0, 0)), (180.0, 120.0))
        inspect(run("reverse"), bytes((0, 0, 255)), (595.276, 841.89))
        inspect(run("defaults"), bytes((255, 0, 0)), (595.276, 841.89))
        for mode, name in (("image", "art/mark.png"), ("font", "fonts/test.ttf")):
            path = root / "styles" / name
            original = path.read_bytes()
            path.unlink()
            assert not run(mode).exists()
            path.write_bytes(original)
        probe = run("probe")
        inspect_print_probe(probe)
        reject_redirected_contents(probe, work)
    print("6 standalone consumer cases passed")


if __name__ == "__main__":
    main()
