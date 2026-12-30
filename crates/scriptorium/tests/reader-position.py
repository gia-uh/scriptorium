"""Check an installed CLI's public HTML book in Chromium at a nested URL."""

import argparse
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import shutil
import subprocess
import tempfile
from threading import Thread

from playwright.sync_api import expect, sync_playwright


def verify(url, chromium, screenshots):
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(
            executable_path=chromium, args=["--disable-dev-shm-usage"]
        )
        context = browser.new_context(
            viewport={"width": 390, "height": 844}, service_workers="block"
        )

        def open_reader(chapter):
            page = context.new_page()
            page.goto(url, wait_until="domcontentloaded")
            page.wait_for_function(
                "window.scriptoriumReader?.chapter === " + str(chapter)
            )
            return page

        def visible_position(page, name):
            page.wait_for_function("scriptoriumReader.counted")
            figure = page.locator("#book #fig-faro")
            figure.wait_for(state="visible")
            position = figure.evaluate("""figure => {
                const rect = figure.getBoundingClientRect();
                const stage = document.querySelector('#stage').getBoundingClientRect();
                return {
                    visible: rect.left < stage.right && rect.right > stage.left
                        && rect.top < stage.bottom && rect.bottom > stage.top,
                    page: scriptoriumReader.page,
                    size: getComputedStyle(document.documentElement)
                        .getPropertyValue('--reader-size'),
                    mode: document.documentElement.dataset.mode,
                };
            }""")
            screenshot = page.screenshot(animations="disabled")
            if screenshots:
                (screenshots / f"{name}.png").write_bytes(screenshot)
            return position, screenshot

        page = open_reader(0)
        page.mouse.click(195, 422)
        page.locator("#btn-toc").click()
        page.locator('#toc-list a[data-id="chap-regreso"]').click()
        page.wait_for_function("scriptoriumReader.chapter === 3")
        # The sliding contents panel can still intercept the next tap.
        expect(page.locator("#toc")).not_to_be_in_viewport()
        link = page.locator('#book a[href="#chap-faro"]')
        link.evaluate("link => scriptoriumReader.goTo(link)")
        link.click()
        page.wait_for_function("scriptoriumReader.chapter === 1")
        expect(page.locator("#book #chap-faro")).to_be_in_viewport()
        page.mouse.click(195, 422)
        page.locator("#btn-settings").click()
        page.locator('[data-font="1"]').click()
        page.locator('[data-mode="dark"]').click()
        page.keyboard.press("Escape")
        page.keyboard.press("ArrowRight")
        before, before_pixels = visible_position(page, "before")
        assert before["visible"] and before["size"] == "19px" and before["mode"] == "dark", before
        page.close()

        page = open_reader(1)
        after, after_pixels = visible_position(page, "after")
        assert after == before, (before, after)
        assert before_pixels == after_pixels, "Visible reader changed after reopening"
        page.evaluate("localStorage.removeItem('book:/nested/book/web/')")
        page.close()
        page = open_reader(0)
        assert page.evaluate("document.documentElement.dataset.mode") == "light"
        assert page.evaluate("getComputedStyle(document.documentElement).getPropertyValue('--reader-size')") == "18px"
        browser.close()
        print(f"Restored visible reader position {after}; clear-state control passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--chromium")
    parser.add_argument("--screenshots", type=Path)
    args = parser.parse_args()
    fixture = Path(__file__).resolve().parents[3] / "examples/html-book"
    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary)
        book = root / "nested/book"
        shutil.copytree(fixture, book, ignore=shutil.ignore_patterns("web", "*.pdf"))
        subprocess.run(
            [args.binary.resolve(), "render", "scriptorium.yaml", "--only", "web", "--no-execute"],
            cwd=book, check=True,
        )
        handler = partial(SimpleHTTPRequestHandler, directory=root)
        with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
            server_thread = Thread(target=server.serve_forever)
            server_thread.start()
            try:
                verify(f"http://127.0.0.1:{server.server_port}/nested/book/web/",
                       args.chromium, args.screenshots)
            finally:
                server.shutdown()
                server_thread.join()


if __name__ == "__main__":
    main()
