"""Run the built CLI outside the checkout with synthetic preview inputs."""
from concurrent.futures import ThreadPoolExecutor
import hashlib
import http.client
import io
import json
import os
from pathlib import Path
import platform
import re
import signal
import stat
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlsplit

from pypdf import PdfReader


class CheckFailed(RuntimeError):
    pass


def require(condition, message):
    if not condition:
        raise CheckFailed(message)


def wait_for(check, message, seconds=30):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        result = check()
        if result:
            return result
        time.sleep(0.04)
    raise RuntimeError(message)


def verify_windows_acl(path):
    import ctypes
    from ctypes import wintypes

    security = ctypes.WinDLL("advapi32", use_last_error=True)
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    pointer = ctypes.c_void_p
    security.GetFileSecurityW.argtypes = [
        wintypes.LPCWSTR, wintypes.DWORD, pointer, wintypes.DWORD,
        ctypes.POINTER(wintypes.DWORD),
    ]
    security.GetFileSecurityW.restype = wintypes.BOOL
    security.ConvertSecurityDescriptorToStringSecurityDescriptorW.argtypes = [
        pointer, wintypes.DWORD, wintypes.DWORD,
        ctypes.POINTER(pointer), ctypes.POINTER(wintypes.DWORD),
    ]
    security.ConvertSecurityDescriptorToStringSecurityDescriptorW.restype = wintypes.BOOL
    kernel.LocalFree.argtypes = [pointer]
    kernel.LocalFree.restype = pointer

    owner_and_dacl = 0x5
    needed = wintypes.DWORD()
    security.GetFileSecurityW(str(path), owner_and_dacl, None, 0, ctypes.byref(needed))
    require(needed.value > 0, f"security descriptor size query failed ({ctypes.get_last_error()})")
    descriptor = ctypes.create_string_buffer(needed.value)
    require(security.GetFileSecurityW(
        str(path), owner_and_dacl, descriptor, needed, ctypes.byref(needed),
    ), f"security descriptor read failed ({ctypes.get_last_error()})")
    text = pointer()
    require(security.ConvertSecurityDescriptorToStringSecurityDescriptorW(
        descriptor, 1, owner_and_dacl, ctypes.byref(text), None,
    ), f"security descriptor conversion failed ({ctypes.get_last_error()})")
    try:
        # Protected DACL, one unconditional file-access ACE, for its owner.
        raw = ctypes.wstring_at(text)
        require(re.fullmatch(
            r"O:([A-Z0-9-]+)D:P(?:AI)?\(A;;(?:FA|0x1f01ff);;;\1\)", raw, re.I,
        ) is not None, "launch file did not have a protected owner-only DACL")
    finally:
        kernel.LocalFree(text)


class Session:
    def __init__(self, binary, project, runtime, *, live=False, caller=None):
        env = os.environ.copy()
        env.update(TMP=str(runtime), TEMP=str(runtime), TMPDIR=str(runtime))
        argv = [str(binary), "dev"]
        if caller is not None:
            argv.append(str(project / "scriptorium.yaml"))
        if not live:
            argv.append("--no-execute")
        self.process = subprocess.Popen(
            argv,
            cwd=caller or project, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            creationflags=subprocess.CREATE_NEW_PROCESS_GROUP if os.name == "nt" else 0,
        )
        self.file = None
        self.token = ""
        self.runtime = runtime

    def __enter__(self):
        # Use a timer with communicate on failure so a stalled launch cannot
        # leave a child alive or print its captured streams in a traceback.
        with ThreadPoolExecutor(max_workers=1) as pool:
            try:
                line = pool.submit(self.process.stdout.readline).result(timeout=15)
                receipt = line.decode().strip()
                require(receipt and "://" not in receipt, "invalid launch receipt")
                self.file = Path(receipt)
                require(self.file.is_absolute(), "launch receipt was relative")
                # Windows can print an absolute verbatim path. Match the
                # actual directory instead of comparing its spelling.
                require(any(parent.exists() and parent.samefile(self.runtime)
                            for parent in self.file.parents),
                        "launch file was outside the isolated runtime")
                private = urlsplit(self.file.read_text(encoding="ascii"))
                self.token = private.fragment
                require(private.scheme == "http" and private.hostname == "127.0.0.1"
                        and private.port and private.path == "/" and not private.query
                        and len(self.token) == 64, "invalid private launch link")
                self.host = private.netloc
                if os.name == "posix":
                    require(stat.S_IMODE(self.file.stat().st_mode) == 0o600,
                            "launch file was not owner-only")
                    require(stat.S_IMODE(self.file.parent.stat().st_mode) == 0o700,
                            "session directory was not owner-only")
                else:
                    verify_windows_acl(self.file)
                return self
            except Exception as error:
                status = self.process.poll()
                if status is None:
                    self.process.kill()
                self.process.communicate()
                detail = str(error) if isinstance(error, CheckFailed) else type(error).__name__
                raise RuntimeError(f"private native startup failed ({detail}; exit {status})") from None

    def __exit__(self, *_):
        try:
            if self.process.poll() is None:
                self.process.send_signal(signal.CTRL_BREAK_EVENT if os.name == "nt" else signal.SIGINT)
            stdout, stderr = self.process.communicate(timeout=20)
        except BaseException:
            self.process.kill()
            self.process.communicate()
            raise RuntimeError("native shutdown did not finish") from None
        require(self.process.returncode == 0, "native shutdown failed")
        require(not stdout and b"http://127.0.0.1:" not in stderr
                and self.token.encode() not in stderr, "launch link leaked to captured streams")
        require(not self.file.parent.exists(), "session directory survived shutdown")

    def request(self, route, body=None, *, auth=True, headers=None):
        request_headers = {"Sec-Fetch-Site": "same-origin"}
        if auth:
            request_headers["Authorization"] = "Bearer " + self.token
        if body is not None:
            request_headers.update(Origin="http://" + self.host)
            request_headers["Content-Type"] = "application/json"
        request_headers.update(headers or {})
        connection = http.client.HTTPConnection(self.host, timeout=30)
        try:
            connection.request("POST" if body is not None else "GET", route,
                               None if body is None else json.dumps(body), request_headers)
            with connection.getresponse() as response:
                data = response.read()
                require(self.token.encode() not in data, "launch capability leaked in response")
                return response.status, data
        except (OSError, http.client.HTTPException):
            raise RuntimeError("native preview HTTP exchange failed") from None
        finally:
            connection.close()

    def state(self):
        status, body = self.request("/state")
        require(status == 200, "authorized state request failed")
        return json.loads(body)

    def ready(self, after=0):
        latest = {}

        def check():
            latest.update(self.state())
            return latest["exportable"] and latest["revision"] > after and latest

        try:
            return wait_for(check, "preview never offered the new revision")
        except RuntimeError as error:
            # request() already checked this response for the launch capability.
            phase = latest.get("phase")
            revision = latest.get("revision")
            diagnostic = latest.get("error")
            raise RuntimeError(f"{error} (phase {phase}, revision {revision}, error {diagnostic})") from None

    def preview(self, state, expected):
        revision = state["revision"]
        unit = state["display"]["units"][0]["id"]
        status, body = self.request(f"/unit/{revision}/{unit}")
        require(status == 200 and expected.encode() in body, "preview content was stale")
        return json.loads(body)

    def export(self, state, edition="pdf"):
        return self.request("/export", {"revision": state["revision"], "edition": edition})


def refused(result, expected):
    status, body = result
    require(status == expected and not body.startswith(b"%PDF"),
            f"expected HTTP {expected} without PDF bytes, got HTTP {status}")


def phase(session, name, after):
    return wait_for(
        lambda: (state := session.state())["revision"] > after
        and state["phase"] == name and state,
        f"revision after {after} did not reach {name}",
    )


def coverage_recovery(binary, root, runtime):
    project = root / "watched"
    project.mkdir()
    manifest = project / "scriptorium.yaml"
    manifest.write_text(
        "files: [chapter.md]\noutputs:\n  pdf: {format: pdf}\n  draft: {format: pdf}\n",
        encoding="utf-8",
    )
    chapter = project / "chapter.md"
    chapter.write_text("# Observation\n\nRetained PDF marker.\n", encoding="utf-8")
    (project / "shape.svg").write_text(
        '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">'
        '<rect width="10" height="10" fill="red"/></svg>', encoding="utf-8",
    )
    parked = root / "parked"
    blocker = root / "blocker"
    blocker.write_text("A regular file cannot be watched as a directory.", encoding="utf-8")
    with Session(binary, project, runtime, caller=root) as session:
        first = session.ready()
        status, previous_pdf = session.export(first)
        require(status == 200 and "Retained PDF marker." in text(previous_pdf),
                "coverage fixture did not establish a good PDF")
        # Give the first explicit render enough work for the second edition to
        # stay queued while the watched directory is replaced.
        chapter.write_text(
            "# Slow revision\n\n![Shape](shape.svg)\n\n" + "\\newpage\n\n".join(
                f"Pagination marker {index}.\n\n" for index in range(250)
            ), encoding="utf-8",
        )
        active = session.ready(first["revision"])
        preview = session.preview(active, "Shape")
        old_assets = [f"/assets/{active['revision']}/{i}" for i in preview["assets"]]
        require(old_assets and all(session.request(path)[0] == 200 for path in old_assets),
                "coverage fixture did not establish the active asset map")
        with ThreadPoolExecutor(max_workers=2) as pool:
            rendering = pool.submit(session.export, active)
            wait_for(lambda: session.state()["rendering"] == {
                "revision": active["revision"], "edition": "pdf",
            }, "full render did not start")
            queued = pool.submit(session.export, active, "draft")
            wait_for(lambda: session.state()["queuedExports"] == 1,
                     "second edition did not wait for the active render")
            project.rename(parked)
            blocker.rename(project)
            stale = phase(session, "Rescanning", active["revision"])
            require(not stale["exportable"] and stale["error"]
                    and stale["previousBook"] == {"revision": first["revision"], "edition": "pdf"},
                    "coverage loss did not retain the labeled previous PDF")
            require(all(session.request(path) == (404, b"Asset unavailable") for path in old_assets),
                    "coverage loss left the old asset map accessible")
            retained = first["display"]["units"][0]["id"]
            require(session.request(f"/book/{first['revision']}/pdf/{retained}") == (200, previous_pdf),
                    "coverage loss did not serve the original bytes under the previous label")
            refused(rendering.result(timeout=10), 409)
            refused(queued.result(timeout=10), 409)
            refused(session.export(stale), 409)
            # The replacement makes registration fail. Observe the retry
            # diagnostic change, then hold the fault through another retry.
            retry = wait_for(lambda: (state := session.state())["phase"] == "Rescanning"
                             and state["error"] != stale["error"] and state,
                             "watch registration did not report a failed retry")
            deadline = time.monotonic() + 1.2
            while time.monotonic() < deadline:
                state = session.state()
                require(state["revision"] == retry["revision"] and state["phase"] == "Rescanning"
                        and not state["exportable"], "failed retry changed the revision or opened export")
                time.sleep(0.04)
            refused(session.export(retry), 409)
        project.unlink()
        (parked / chapter.name).write_text("# Observation\n\nRestored PDF marker.\n",
                                          encoding="utf-8")
        parked.rename(project)
        restored = session.ready(active["revision"])
        require(restored["revision"] >= retry["revision"], "recovery published an obsolete revision")
        session.preview(restored, "Restored PDF marker.")
        status, pdf = session.export(restored)
        require(status == 200 and "Restored PDF marker." in text(pdf)
                and "Retained PDF marker." not in text(pdf), "coverage recovery exported stale content")
        print(f"Coverage recovery: previous r{first['revision']}, active r{active['revision']}, "
              f"retry r{retry['revision']}, restored r{restored['revision']}")


def text(pdf):
    document = PdfReader(io.BytesIO(pdf))
    return "\n".join(page.extract_text() for page in document.pages)


def main(binary):
    if os.name == "posix":
        os.umask(0o022)
    if os.name == "nt":
        # A runner service can start Python without a console. Attach a
        # console before launching the isolated process group for Ctrl+Break.
        from ctypes import windll
        if not windll.kernel32.GetConsoleCP():
            require(windll.kernel32.AllocConsole(), "could not allocate a test console")
    print(f"{platform.platform()} / {platform.machine()} / Python {platform.python_version()}")
    print("Executable SHA256", hashlib.sha256(binary.read_bytes()).hexdigest())
    with tempfile.TemporaryDirectory(prefix="native-dev-") as directory:
        root = Path(directory)
        project = root / "input"
        runtime = root / "runtime"
        project.mkdir()
        runtime.mkdir()
        manifest = project / "scriptorium.yaml"
        manifest.write_text("files: [chapter.md]\n", encoding="utf-8")
        chapter = project / "chapter.md"
        chapter.write_text("# Native preview\n\nFirst preview marker.\n", encoding="utf-8")
        with Session(binary, project, runtime) as session:
            status, bootstrap = session.request("/", auth=False, headers={"Sec-Fetch-Site": "none"})
            require(status == 200 and b"First preview marker" not in bootstrap, "invalid bootstrap")
            for headers in ({}, {"Origin": "null"}, {"Host": "example.invalid"},
                            {"Origin": "http://example.invalid"}, {"X-Forwarded-Host": session.host}):
                status, body = session.request("/state", auth=bool(headers), headers=headers)
                require(status == 403 and body == b"Forbidden", "access control failed")
            first = session.ready()
            session.preview(first, "First preview marker.")
            status, pdf = session.export(first)
            require(status == 200 and "First preview marker." in text(pdf), "initial PDF was wrong")
            replacement = project / "replacement.md"
            replacement.write_text("# Native preview\n\nSecond preview marker.\n", encoding="utf-8")
            replacement.replace(chapter)
            status, body = session.export(first)
            require(status == 409 and not body.startswith(b"%PDF"), "old export was committed")
            edited = session.ready(first["revision"])
            session.preview(edited, "Second preview marker.")
            status, pdf = session.export(edited)
            require(status == 200 and "Second preview marker." in text(pdf)
                    and "First preview marker." not in text(pdf), "updated PDF was wrong")
            clean = root / "clean.pdf"
            completed = subprocess.run(
                [str(binary), "build", "scriptorium.yaml", "--no-execute", "-o", str(clean)],
                cwd=project, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False,
            )
            require(completed.returncode == 0 and clean.exists(), "clean native render failed")
            require(text(pdf) == text(clean.read_bytes()), "clean and edited PDFs had different text")
            chapter.unlink()
            broken = wait_for(lambda: (state := session.state())["phase"] == "Build failed" and state,
                              "missing chapter did not invalidate the current revision")
            require(not broken["exportable"], "failed build still allowed export")
            refused(session.export(edited), 409)
            refused(session.export(broken), 422)
            chapter.write_text("# Native preview\n\nRecovered preview marker.\n", encoding="utf-8")
            restored = session.ready(broken["revision"])
            session.preview(restored, "Recovered preview marker.")
            status, pdf = session.export(restored)
            require(status == 200 and "Recovered preview marker." in text(pdf), "PDF recovery failed")
            svg = ('<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12">'
                   '<rect width="12" height="12" fill="red"/></svg>')
            external = root / "approved.svg"
            external.write_text(svg, encoding="utf-8")
            sibling = root / "unlisted.svg"
            sibling.write_text(svg.replace("red", "green"), encoding="utf-8")
            (project / "internal.svg").write_text(svg.replace("red", "blue"), encoding="utf-8")
            link = project / "alias.svg"
            link.symlink_to("internal.svg")
            chapter.write_text("# Native preview\n\n"
                               "![Approved](../approved.svg) ![Internal](alias.svg)\n",
                               encoding="utf-8")
            with_assets = session.ready(restored["revision"])
            preview = session.preview(with_assets, "Approved")
            payloads = [session.request(f"/assets/{with_assets['revision']}/{i}")
                        for i in preview["assets"]]
            require(all(status == 200 for status, _ in payloads)
                    and any(b'fill="red"' in body for _, body in payloads)
                    and any(b'fill="blue"' in body for _, body in payloads),
                    "approved asset bytes were wrong")
            denied_status, denied_body = session.request(
                f"/assets/{with_assets['revision']}/unlisted.svg"
            )
            require(denied_status == 404 and b'fill="green"' not in denied_body
                    and all(b'fill="green"' not in body for _, body in payloads),
                    "asset IDs granted a sibling")
            old_assets = [f"/assets/{with_assets['revision']}/{i}" for i in preview["assets"]]
            link.unlink()
            link.symlink_to("../approved.svg")
            require(session.export(with_assets)[0] == 409, "retarget left the old export usable")
            denied = wait_for(lambda: (state := session.state())["phase"] == "Build failed" and state,
                              "link escape was not denied")
            require(not denied["exportable"], "a failed grant remained exportable")
            require(all(session.request(path) == (404, b"Asset unavailable") for path in old_assets),
                    "retarget left the previous asset map accessible")
            link.unlink()
            link.symlink_to("internal.svg")
            recovered = session.ready(denied["revision"])
            recovered_preview = session.preview(recovered, "Internal")
            require(any(status == 200 and b'fill="blue"' in body
                        for status, body in (session.request(f"/assets/{recovered['revision']}/{i}")
                                             for i in recovered_preview["assets"])),
                    "recovery did not serve the validated internal asset")
            require(all(session.request(path) == (404, b"Asset unavailable") for path in old_assets),
                    "recovery re-enabled a revoked asset map")
            require(not (project / "book.pdf").exists(), "dev wrote a configured destination")
            # This trusted direct reference is a separate exact grant.
            chapter.write_text("# Native preview\n\n![Sibling](../unlisted.svg)\n", encoding="utf-8")
            direct = session.ready(recovered["revision"])
            preview = session.preview(direct, "Sibling")
            require(any(status == 200 and b'fill="green"' in body
                        for status, body in (session.request(f"/assets/{direct['revision']}/{i}")
                                             for i in preview["assets"])),
                    "direct trusted sibling reference did not create an exact grant")

            outside = root / "outside"
            elsewhere = root / "elsewhere"
            outside.mkdir()
            elsewhere.mkdir()
            (outside / "art.svg").write_text(svg.replace("red", "orange"), encoding="utf-8")
            (elsewhere / "art.svg").write_text(svg.replace("red", "purple"), encoding="utf-8")
            indirect = root / "indirect"
            indirect.symlink_to(outside, target_is_directory=True)
            chapter.write_text("# Native preview\n\n![Indirect](../indirect/art.svg)\n",
                               encoding="utf-8")
            rejected = phase(session, "Build failed", direct["revision"])
            require("indirect" in rejected["error"] and not rejected["exportable"],
                    "external path with a linked directory was not diagnosed")
            refused(session.export(rejected), 422)
            if os.name == "nt":
                indirect.rmdir()
            else:
                indirect.unlink()
            indirect.symlink_to(elsewhere, target_is_directory=True)
            retargeted = phase(session, "Build failed", rejected["revision"])
            require("indirect" in retargeted["error"] and not retargeted["exportable"],
                    "external path gained a grant after retargeting")
            refused(session.export(retargeted), 422)
        chapter.write_text(
            "# Live execution\n\n```python {run echo=false}\n"
            "from pathlib import Path\n"
            "print(Path('helper-input.txt').read_text(encoding='utf-8'))\n```\n",
            encoding="utf-8",
        )
        helper_input = project / "helper-input.txt"
        helper_input.write_text("Captured native helper.", encoding="utf-8")
        with Session(binary, project, runtime, live=True) as session:
            first = session.ready()
            require(first["live"], "live execution was not enabled")
            session.preview(first, "Captured native helper.")
            helper_input.write_text("Updated native helper.", encoding="utf-8")
            edited = session.ready(first["revision"])
            session.preview(edited, "Updated native helper.")
            status, pdf = session.export(edited)
            require(status == 200 and "Updated native helper." in text(pdf)
                    and "Captured native helper." not in text(pdf), "live export used stale helper input")
            require(not (project / ".scriptorium").exists(), "live dev wrote a project cache")
        if os.name == "nt":
            coverage_recovery(binary, root, runtime)
    print("Native dev launch, access denial, edit, stale export, clean comparison, recovery and shutdown passed")


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
