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
            finally:
                browser.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("--chromium")
    args = parser.parse_args()
    main(args.binary.resolve(strict=True), args.chromium)
