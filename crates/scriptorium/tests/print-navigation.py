"""Check fixed slide diagnostics and visible, clickable print chapter references."""

import argparse
from pathlib import Path
import subprocess
import tempfile

import fitz


THEMES = ("article", "base", "book", "deck", "formal", "note", "report",
          "speaker", "syalia", "uh")
EDITIONS = ("standard", "compact", "letter")


def render(binary, root, source, *options):
    command = [binary, "render", source, "--no-execute", *options]
    result = subprocess.run(command, cwd=root, capture_output=True, text=True)
    print(command, result.returncode, result.stdout, result.stderr, flush=True)
    result.check_returncode()
    return result.stdout + result.stderr


def slides(binary, root):
    line = "START " + "Alpha Bravo Charlie Delta Echo Foxtrot " * 7 + "END"
    cases = {
        "right": f'<div style="white-space:nowrap">{line}</div>',
        "left": '<div style="position:relative;left:-30mm">Edge probe</div>',
        "vertical": "\n".join(f"- Entry {i}" for i in range(1, 21)),
        "top": '<div style="position:relative;top:-100mm">Hidden line</div>',
        "top-partial": (
            '<div style="position:relative;top:-30mm"><div>Hidden line</div>'
            '<div style="margin-top:34mm">Visible line</div></div>'
        ),
        "fit": '<div style="white-space:nowrap">START Alpha Bravo END</div>',
    }
    for name, body in cases.items():
        (root / f"{name}.md").write_text(
            f"---\ntheme: deck\ntitle: Limits\n---\n\n## Fixed frame\n\n{body}\n",
            encoding="utf-8",
        )
        log = render(binary, root, f"{name}.md")
        warning = (
            "slide 2 overflows its fixed content area; shorten its content "
            "or move some of it to a new authored slide"
        )
        with fitz.open(root / f"{name}.pdf") as pdf:
            assert len(pdf) == 2, (name, len(pdf))
            assert all(page.rect == fitz.Rect(0, 0, 720, 405) for page in pdf), name
            assert "Limits" in pdf[0].get_text(), name
            page = pdf[1]
            text = page.get_text()
            assert "Fixed frame" in text and "2 / 2" in text, (name, text)
            if name in ("fit", "right"):
                assert "START Alpha Bravo" in text, (name, text)
                assert ("END" in text) == (name == "fit"), (name, text)
            if name in ("top", "top-partial"):
                assert "Hidden line" not in text, (name, text)
                assert ("Visible line" in text) == (name == "top-partial"), (name, text)
        assert log.count(warning) == (name != "fit"), (name, log)
        assert log.count("overflows its fixed content area") == log.count(warning), (name, log)
        print(f"PASS slide {name}", flush=True)


def chapter_targets(path, theme):
    titles = ("Solar chapter", "Lunar chapter")
    with fitz.open(path) as pdf:
        pages = {}
        for title in titles:
            numbered = [row for row in pdf.get_toc(simple=False) if row[1] == title]
            assert len(numbered) == 1, (path, title, pdf.get_toc())
            pages[title] = numbered[0][3]
        assert pages[titles[0]]["page"] < pages[titles[1]]["page"], (path, pages)
        for index, title in enumerate(titles):
            other = titles[1 - index]
            destination = pages[other]
            start = pages[title]["page"]
            stop = pages[other]["page"] if index == 0 else len(pdf)
            label = (f"Chapter {2 - index} (p. {destination['page'] + 1})"
                     if theme == "book" else other)
            expected = f"Consult {label}."
            source_pages = [
                page for page in pdf.pages(start, stop)
                if expected in " ".join(page.get_text().split())
            ]
            assert len(source_pages) == 1, (path, expected, start, stop)
            page = source_pages[0]
            hits = page.search_for(label)
            links = page.get_links()
            matched = [
                (ink, link) for ink in hits for link in links
                if ink.intersects(link["from"])
                and link.get("page") == destination["page"]
                and abs(link["to"].y - destination["to"].y) < 2
            ]
            assert matched, (path, label, destination, hits, links)
            ink, _ = matched[0]
            painted = page.get_pixmap(clip=ink, dpi=144, colorspace=fitz.csGRAY)
            assert min(painted.samples) < 128, (path, label)
            text = " ".join(page.get_text().split())
            assert f"Plate {index + 1}." in text, (path, text)
        for page in pdf:
            if path.stem == "compact":
                assert abs(page.rect.width - 419.53) < 0.1, (path, page.rect)
                assert abs(page.rect.height - 595.28) < 0.1, (path, page.rect)
            if path.stem == "letter":
                assert page.rect == fitz.Rect(0, 0, 612, 792), (path, page.rect)


def chapters(binary, root, themes):
    for theme in themes:
        case = root / theme
        case.mkdir()
        (case / "project.yaml").write_text(f"""theme: {theme}
files: [solar.md, lunar.md]
vars:
  title: Chapter navigation
  figure-label: Plate
outputs:
  standard: {{format: pdf}}
  compact: {{format: pdf, page: {{size: A5, margin: 11mm}}}}
  letter: {{format: pdf, page: {{size: Letter, margin: 16mm}}}}
""", encoding="utf-8")
        for title, other in (("Solar", "lunar"), ("Lunar", "solar")):
            (case / f"{title.lower()}.md").write_text(f"""# {title} chapter {{#chap-{title.lower()}}}

Consult @chap-{other}.

<figure id="fig-{title.lower()}"><figcaption>{title} sample</figcaption></figure>
""", encoding="utf-8")
        render(binary, case, "project.yaml")
        for edition in EDITIONS:
            chapter_targets(case / f"{edition}.pdf", theme)
            print(f"PASS chapter references {theme} {edition}", flush=True)


def bibliography(binary, root):
    (root / "bibliography.md").write_text("""---
theme: formal
title: Typeface probe
bibliography:
  sample: Synthetic bibliography entry.
---

# Body

See the source [@sample].
""", encoding="utf-8")
    render(binary, root, "bibliography.md")
    with fitz.open(root / "bibliography.pdf") as pdf:
        traces = [
            (page, span, "".join(chr(char[0]) for char in span["chars"]))
            for page in pdf for span in page.get_texttrace()
        ]
        entry = [span for _, span, text in traces if "Synthetic bibliography entry." in text]
        assert len(entry) == 1 and entry[0]["font"] == "LiberationSerif", entry
        page, arrow, _ = next(trace for trace in traces if "↩" in trace[2])
        assert all(glyph > 0 for code, glyph, _, _ in arrow["chars"] if code == ord("↩"))
        links = [link for link in page.get_links() if link["kind"] == fitz.LINK_GOTO]
        assert len(links) == 2, links
        assert links[0]["to"].y > links[1]["to"].y, links
    render(binary, root, "bibliography.md", "--html")
    html = (root / "bibliography.html").read_text()
    assert 'Synthetic bibliography entry. ↩ <a class="cite-back"' in html
    print("PASS bibliography font, links and ordinary HTML", flush=True)


def long_entries(binary, root):
    title = "A deliberately long chapter heading " + "with several ordinary words " * 7 + "Final label"
    url = "https://example.test/reference/" + "%C3%A9" * 45 + "URL-END"
    (root / "long-entries.md").write_text(f"""---
theme: book
title: Long entries
---

::: toc
:::

\\newpage

# {title}

1. {url}
""", encoding="utf-8")
    render(binary, root, "long-entries.md")
    with fitz.open(root / "long-entries.pdf") as pdf:
        assert len(pdf) == 2, len(pdf)
        contents, chapter = pdf[0], pdf[1]
        label_text = contents.get_text().replace("\u00ad\n", "")
        assert title in " ".join(label_text.split())
        assert url in "".join(chapter.get_text().split())
        assert "2" in contents.get_text().split()
        for page in pdf:
            for block in page.get_text("dict")["blocks"]:
                for line in block.get("lines", []):
                    for span in line["spans"]:
                        assert span["bbox"][2] <= page.rect.width - 55, span["bbox"]
        links = [link for link in contents.get_links() if link["kind"] == fitz.LINK_GOTO]
        assert links and all(link["page"] == chapter.number for link in links), links
    print("PASS wrapped contents label, page number, target and plain URL", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--output", type=Path, help="retain the generated test artifacts")
    parser.add_argument("--case", choices=("slides", "chapters", "bibliography", "long-entries", "all"), default="all")
    parser.add_argument("--theme", choices=THEMES)
    args = parser.parse_args()
    binary = args.binary.resolve()
    with tempfile.TemporaryDirectory() as temporary:
        root = args.output.resolve() if args.output else Path(temporary)
        root.mkdir(exist_ok=True)
        if args.case in ("slides", "all"):
            slides(binary, root)
        if args.case in ("chapters", "all"):
            chapters(binary, root, (args.theme,) if args.theme else THEMES)
        if args.case in ("bibliography", "all"):
            bibliography(binary, root)
        if args.case in ("long-entries", "all"):
            long_entries(binary, root)


if __name__ == "__main__":
    main()
