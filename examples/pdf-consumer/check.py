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
    print("5 standalone consumer cases passed")


if __name__ == "__main__":
    main()
