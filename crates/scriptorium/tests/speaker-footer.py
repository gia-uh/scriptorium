"""Verify the painted running headings in the installed CLI's speaker PDF."""

import argparse
from pathlib import Path
import shutil
import subprocess
import tempfile

import fitz


def verify(pdf, headings, crops):
    with fitz.open(pdf) as document:
        assert len(document) == len(headings) == 4
        for number, (page, heading) in enumerate(zip(document, headings), 1):
            assert abs(page.rect.width - 720) < 0.1, page.rect
            assert abs(page.rect.height - 405) < 0.1, page.rect
            assert heading in page.get_text(clip=fitz.Rect(0, 0, 720, 72))
            footer = fitz.Rect(0, 374, 720, 405)
            text = page.get_text(clip=footer)
            assert heading in text.splitlines(), (number, heading, text)
            assert str(number) in text.splitlines(), (number, text)
            symbols = [
                (span["font"], glyph)
                for span in page.get_texttrace()
                for code, glyph, (_, y), _ in span["chars"]
                if code == ord("≈") and footer.y0 <= y <= footer.y1
            ]
            assert len(symbols) == heading.count("≈"), (number, symbols)
            assert all(glyph > 0 for _, glyph in symbols), (number, symbols)
            if crops:
                page.get_pixmap(clip=footer, dpi=216).save(crops / f"footer-{number}.png")
            print(f"Page {number}: {heading!r}, footer glyphs {symbols}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--crops", type=Path)
    args = parser.parse_args()
    fixture = Path(__file__).resolve().parents[3] / "examples/speaker.md"
    headings = [line[2:] for line in fixture.read_text().splitlines() if line.startswith("# ")]
    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary)
        shutil.copyfile(fixture, root / fixture.name)
        subprocess.run(
            [args.binary.resolve(), "render", fixture.name, "--no-execute"],
            cwd=root, check=True,
        )
        verify(root / "speaker.pdf", headings, args.crops)
        subprocess.run(
            [args.binary.resolve(), "render", fixture.name, "--no-execute", "--html"],
            cwd=root, check=True,
        )
        html = (root / "speaker.html").read_text(encoding="utf-8")
        assert 'lang="" aria-hidden="true"' not in html


if __name__ == "__main__":
    main()
