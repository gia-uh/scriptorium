"""Exercise the installed dev shell and its sandboxed position reporter."""
import argparse
from pathlib import Path
import re
import runpy
import tempfile

from playwright.sync_api import Error, expect, sync_playwright

helpers = runpy.run_path(str(Path(__file__).with_name("native-dev.py")))
Session = helpers["Session"]
require = helpers["require"]
phase = helpers["phase"]
wait_for = helpers["wait_for"]
refused = helpers["refused"]


def check_staged_image(page, binary, root, absolute):
    root = root.resolve()
    project = root / "project"
    shared = root / "shared"
    runtime = root / "runtime"
    for path in (project, shared, runtime):
        path.mkdir(parents=True)
    original = shared / "diagram.svg"
    red = (b'<svg xmlns="http://www.w3.org/2000/svg" width="60" height="50">'
           b'<rect width="60" height="50" fill="#ff0000"/></svg>')
    original.write_bytes(red)
    (shared / "sibling.svg").write_bytes(red)
    source = project / "note.md"
    (project / "scriptorium.yaml").write_text("files: [note.md]\n", encoding="utf-8")
    reference = original.as_posix() if absolute else "../shared/diagram.svg"
    manuscript = f"# Staged image\n\n![Diagram](<{reference}>)\n"
    started = root / "started"
    release = root / "release"
    helper = f"""
```python {{run echo=false}}
from pathlib import Path
from time import monotonic, sleep
staged = Path("../shared/diagram.svg").resolve()
assert not staged.with_name("sibling.svg").exists()
Path({str(started)!r}).write_text(str(staged), encoding="utf-8")
deadline = monotonic() + 30
while not Path({str(release)!r}).exists():
    assert monotonic() < deadline
    sleep(0.02)
```
"""
    source.write_text(manuscript + helper, encoding="utf-8")
    with Session(binary, project, runtime, live=True, caller=root) as session:
        def working_image():
            return wait_for(
                lambda: started.exists() and started.read_text(encoding="utf-8"),
                "helper did not reach the working copy",
            )

        def check_current(state):
            preview = session.preview(state, "Diagram")
            routes = [f"/assets/{state['revision']}/{i}" for i in preview["assets"]]
            require(any(session.request(path) == (200, red) for path in routes),
                    "current revision did not serve the captured image")
            require(str(original) not in preview["html"], "original path leaked in the preview")
            # The shell can retry a timed-out batch of authenticated assets.
            expect(outer).to_have_attribute("data-revision", str(state["revision"]), timeout=30_000)
            expect(image).to_have_attribute("src", re.compile(r"^data:image/svg\+xml"), timeout=30_000)
            require(image.evaluate("node => node.decode().then(() => node.naturalWidth === 60)"),
                    "Chromium did not decode the staged image")
            status, pdf = session.export(state)
            require(status == 200 and pdf.startswith(b"%PDF-"), "current export did not return a PDF")
            return routes

        outer = page.locator('iframe[title="Web preview"]')
        image = page.frame_locator('iframe[title="Web preview"]').get_by_role("img", name="Diagram")
        try:
            require(Path(working_image()).read_bytes() == red, "wrong initial working bytes")
            release.touch()
            first = session.ready()
            try:
                page.goto(session.file.read_text(encoding="ascii"), wait_until="domcontentloaded")
            except Error:
                raise RuntimeError("Private preview navigation failed") from None
            old_routes = check_current(first)
            started.unlink()
            release.unlink()
            source.write_text(manuscript + helper + "\nSecond revision.\n", encoding="utf-8")
            staged = Path(working_image())
            require(staged.is_relative_to(runtime.resolve()) and staged.read_bytes() == red,
                    "helper did not identify captured working bytes")
            staged.unlink()
            require(original.read_bytes() == red, "control original disappeared")
            release.touch()
            failed = wait_for(
                lambda: (state if state["revision"] > first["revision"]
                         and state["phase"] in ("Ready", "Build failed") else None)
                if (state := session.state()) else None,
                "replacement compilation did not settle",
            )
            require(failed["phase"] == "Build failed", "missing staged image published Ready")
            require(not failed["exportable"] and failed["display"]["revision"] == first["revision"],
                    "failed build replaced the old preview or allowed export")
            require("note.md:3:" in failed["error"] and str(root) not in failed["error"],
                    "missing staged image diagnostic lost its source or leaked a path")
            expect(page.locator("#status")).to_contain_text(f"previous preview r{first['revision']}")
            expect(page.locator("#export")).to_be_disabled()
            require(image.evaluate("node => node.naturalWidth === 60"), "stale frame lost its image")
            require(all(session.request(path)[0] == 404 for path in old_routes),
                    "stale asset routes survived invalidation")
            refused(session.export(first), 409)
            refused(session.export(failed), 422)
            source.write_text(manuscript + helper + "\nRecovered revision.\n", encoding="utf-8")
            check_current(session.ready(failed["revision"]))
            print(f"{'absolute' if absolute else 'relative'} staged image passed intact, failure and recovery")
        finally:
            release.touch()


def check_page(page, session, project):
    try:
        page.goto(session.file.read_text(encoding="ascii"), wait_until="domcontentloaded")
    except Error:
        raise RuntimeError("Private preview navigation failed") from None

    frame = page.frame_locator('iframe[title="Web preview"]')
    candidate = frame.get_by_text("Candidate block.", exact=True)
    visible = frame.get_by_text("Visible block.", exact=True)
    candidate.wait_for()
    outer = page.locator('iframe[title="Web preview"]')
    expect(outer).to_have_attribute("sandbox", "allow-scripts")
    page.evaluate("""() => {
        window.position = null;
        addEventListener('message', event => {
            if (event.origin === 'null' && event.source === document.querySelector('#preview iframe')?.contentWindow
                && event.data?.kind === 'position') window.position = event.data;
        });
    }""")
    candidate_id = candidate.get_attribute("data-preview-block")
    visible_id = visible.get_attribute("data-preview-block")
    require(candidate_id and visible_id and candidate_id != visible_id, "missing source block IDs")

    for own, ancestor, visibility, height, expected in (
        ("0", "1", "visible", "80px", visible_id),
        ("1", "0", "visible", "80px", visible_id),
        ("1", "1", "hidden", "80px", visible_id),
        ("1", "1", "visible", "0", visible_id),
        ("0.1", "1", "visible", "80px", candidate_id),
        ("1", "1", "visible", "80px", candidate_id),
    ):
        candidate.evaluate("""async () => {
            scrollTo({top: 0, behavior: 'instant'});
            await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
        }""")
        page.evaluate("window.position = null")
        candidate.evaluate("""async (node, [own, ancestor, visibility, height]) => {
            node.style.cssText = 'height:' + height + ';opacity:' + own + ';visibility:' + visibility;
            node.parentElement.style.opacity = ancestor;
            await document.fonts.ready;
            scrollTo({top: scrollY + node.getBoundingClientRect().top - 10, behavior: 'instant'});
        }""", [own, ancestor, visibility, height])
        wait_for(lambda: page.evaluate("window.position?.offset > 0"),
                 "reporter did not sample the scrolled viewport")
        require(page.evaluate("window.position.block") == expected,
                f"wrong position for opacity {own}/{ancestor}, visibility {visibility}, height {height}")

    first = session.ready()
    image = frame.get_by_role("img", name="Shape")
    expect(image).to_have_attribute("src", re.compile(r"^data:image/svg\+xml"))
    expect(outer).to_have_attribute("data-revision", str(first["revision"]))
    preview = session.preview(first, "Shape")
    old_routes = [f"/assets/{first['revision']}/{i}" for i in preview["assets"]]
    require(old_routes and all(session.request(path)[0] == 200 for path in old_routes),
            "initial asset map was unavailable")
    asset = project / "shape.svg"
    original = asset.read_bytes()
    asset.unlink()
    rebuilding = phase(session, "Building", first["revision"])
    require(rebuilding["display"]["revision"] == first["revision"] and not rebuilding["exportable"],
            "rebuild did not retain the old display while disabling export")
    require(all(session.request(path) == (404, b"Asset unavailable") for path in old_routes),
            "old assets stayed available during rebuild")
    expect(page.locator("#status")).to_contain_text("Build failed")
    expect(page.locator("#status")).to_contain_text(f"previous preview r{first['revision']}")
    expect(outer).to_have_attribute("data-revision", str(first["revision"]))
    require(image.evaluate("node => node.complete && node.naturalWidth > 0"),
            "already displayed image was lost")
    require(all(session.request(path) == (404, b"Asset unavailable") for path in old_routes),
            "failed revision still served old assets")
    replaced = original.replace(b"red", b"blue")
    asset.write_bytes(replaced)
    current = session.ready(first["revision"])
    expect(outer).to_have_attribute("data-revision", str(current["revision"]))
    new_preview = session.preview(current, "Shape")
    require(any(session.request(f"/assets/{current['revision']}/{i}") == (200, replaced)
                for i in new_preview["assets"]), "replacement asset was not served")
    require(all(session.request(path) == (404, b"Asset unavailable") for path in old_routes),
            "recovery re-enabled old assets")
    print(f"Web frame retained r{first['revision']} after deletion and recovered at r{current['revision']}")


def main(binary, chromium):
    with tempfile.TemporaryDirectory(prefix="dev-browser-") as directory:
        root = Path(directory)
        project = root / "input"
        runtime = root / "runtime"
        project.mkdir()
        runtime.mkdir()
        spacer = "\n\n".join(f"Spacer {i}." for i in range(45))
        (project / "scriptorium.yaml").write_text("files: [note.md]\n", encoding="utf-8")
        (project / "note.md").write_text(
            "# Preview\n\n" + spacer + "\n\n"
            '<div><p style="height:80px">Candidate block.</p></div>\n\n'
            "Visible block.\n\n![Shape](shape.svg)\n\n" + spacer,
            encoding="utf-8",
        )
        (project / "shape.svg").write_text(
            '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">'
            '<rect width="10" height="10" fill="red"/></svg>', encoding="utf-8",
        )
        with Session(binary, project, runtime, caller=root) as session, sync_playwright() as pw:
            browser = pw.chromium.launch(executable_path=chromium, args=["--disable-dev-shm-usage"])
            try:
                check_page(browser.new_page(viewport={"width": 900, "height": 700}), session, project)
                for absolute in (True, False):
                    page = browser.new_page()
                    try:
                        check_staged_image(page, binary, root / str(absolute), absolute)
                    finally:
                        page.close()
            finally:
                browser.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("--chromium")
    args = parser.parse_args()
    main(args.binary.resolve(strict=True), args.chromium)
