"""Mutation checks for the public compatibility runner."""

from copy import deepcopy
from pathlib import Path
import runpy

import pytest
from pypdf import PdfWriter
from pypdf.annotations import Link


runner = runpy.run_path(str(Path(__file__).parents[1] / "tools/compare_cli.py"))
tree = runner["tree"]
differences = runner["differences"]


def write_pdf(path, *, pages=2, target=1):
    writer = PdfWriter()
    for _ in range(pages):
        writer.add_blank_page(width=200, height=300)
    writer.add_annotation(0, Link(rect=(0, 0, 20, 20), target_page_index=target))
    writer.write(path)


@pytest.mark.parametrize("mutation", ["export", "page", "link", "status"])
def test_rejects_drift(tmp_path, mutation):
    for name in ("reference", "candidate"):
        root = tmp_path / name
        root.mkdir()
        (root / "mymath.py").write_text("answer = 42\n")
        write_pdf(root / "test.pdf")

    ref_root = tmp_path / "reference"
    candidate_root = tmp_path / "candidate"
    command = {"args": ["tangle", "chapter.md", "--test"], "status": 0, "expected": 0}

    def observation(root):
        files = tree(root)
        # Supply the smoke corpus's other paths so that the comparison starts green.
        files.update({name: "fixture" for name in (
            "book/book.pdf", "docs-site/sound.pdf", "docs-site/site/search.json",
            "html-book/book-a5.pdf", "html-book/book.pdf", "html-book/web/sw.js",
            *(f"extra-{i}.pdf" for i in range(8)),
        )})
        return {"commands": [deepcopy(command)], "files": files}

    reference = observation(ref_root)
    assert differences(reference, observation(candidate_root)) == []

    if mutation == "export":
        (candidate_root / "mymath.py").write_text("answer = 41\n")
        expected = "changed file: mymath.py"
    elif mutation == "page":
        write_pdf(candidate_root / "test.pdf", pages=1, target=0)
        expected = "changed file: test.pdf"
    elif mutation == "link":
        write_pdf(candidate_root / "test.pdf", target=0)
        expected = "changed file: test.pdf"
    else:
        expected = "CLI command observations differ"

    candidate = observation(candidate_root)
    if mutation == "status":
        candidate["commands"][0]["status"] = 1
    assert expected in differences(reference, candidate)
