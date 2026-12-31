"""Check the native public docs site at a nested URL in Chromium."""

from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from threading import Thread

from playwright.sync_api import sync_playwright


def exercise(binary, root):
    project = root / "docs"
    shutil.copytree(Path(__file__).resolve().parents[3] / "examples/docs-site", project,
                    ignore=shutil.ignore_patterns("site", ".scriptorium", "*.pdf"))
    subprocess.run([binary, "render", "scriptorium.yaml", "--only", "site"], cwd=project, check=True)
    handler = partial(SimpleHTTPRequestHandler, directory=root)
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server, sync_playwright() as pw:
        Thread(target=server.serve_forever, daemon=True).start()
        url = f"http://127.0.0.1:{server.server_port}/docs/site/"
        browser = pw.chromium.launch()
        for width in (390, 1440):
            page = browser.new_page(viewport={"width": width, "height": 844})
            errors = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            page.on("response", lambda r: errors.append(r.url) if r.status >= 400 else None)
            for path in sorted((project / "site").glob("*.html")):
                page.goto(url + path.name)
                assert page.evaluate("document.documentElement.scrollWidth <= innerWidth"), path
            page.goto(url)
            page.locator("input[type=search]").fill("sampling")
            page.locator('.search-results a[href*="a-tone.html"]').first.click()
            audio = page.locator("audio")
            audio.evaluate("node => node.load()")
            page.wait_for_function("document.querySelector('audio').duration > 0")
            page.locator('a[href="what-sound-is.html#sec-frequency"]').click()
            page.wait_for_url("**/what-sound-is.html#sec-frequency")
            assert page.locator("#sec-frequency").count() == 1
            assert not errors, errors
            page.close()
            print(width, "native search, audio and navigation passed")
        browser.close()
        server.shutdown()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as scratch:
        exercise(Path(sys.argv[1]).resolve(), Path(scratch))
