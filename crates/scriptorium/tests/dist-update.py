"""Build two stable dist artifacts and exercise the installed updater."""

from base64 import b64encode
from contextlib import contextmanager
from datetime import datetime, timedelta, timezone
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile
from threading import Thread
import zipfile

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey


REPO = "gia-uh/scriptorium"
FLOORS = {
    "x86_64-unknown-linux-gnu": "6.8.0",
    "aarch64-apple-darwin": "15.8.3",
    "x86_64-pc-windows-msvc": "10.0.20348",
}
OLD = "1.0.0"
NEW = "1.0.1"
RECEIPT = "scriptorium.install.json"
MANIFEST_NAME = "scriptorium-update-v1.json"
STABLE = f"/repos/{REPO}/releases/latest"


def digest(data):
    return hashlib.sha256(data).hexdigest()


def pair(binary):
    return digest(binary.read_bytes()), (binary.parent / RECEIPT).read_bytes()


def invoke(args, *, cwd, env=None, expected=0, lines=None):
    command = [str(arg) for arg in args]
    child = subprocess.run(command, cwd=cwd, env=env, text=True, capture_output=True, timeout=180)
    if lines is not None:
        lines.append({"verb": command[1:], "status": child.returncode,
                      "stdout": child.stdout, "stderr": child.stderr})
    if child.returncode != expected:
        raise AssertionError(f"Expected {expected}, got {child.returncode}\n{child.stdout}\n{child.stderr}")
    return child


class Service:
    def __init__(self):
        self.routes = {}
        self.requests = []

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def do_GET(handler):
                self.requests.append((handler.path, handler.headers.get("Accept")))
                assert handler.headers.get("Authorization") is None
                assert handler.headers.get("Cookie") is None
                code, payload, headers = self.routes.get(handler.path, (404, b"", {}))
                handler.send_response(code)
                handler.send_header("Content-Length", str(len(payload)))
                for name, value in headers.items():
                    handler.send_header(name, value)
                handler.end_headers()
                try:
                    handler.wfile.write(payload)
                except (BrokenPipeError, ConnectionResetError):
                    pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.thread = Thread(target=self.server.serve_forever, daemon=True)

    @property
    def port(self):
        return self.server.server_port

    def serve(self, path, payload, *, status=200, **headers):
        self.routes[path] = (status, payload, headers)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *_):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join()


@contextmanager
def stage_checkout(repo):
    files = [
        repo / "Cargo.toml",
        repo / "Cargo.lock",
        repo / "crates/scriptorium/Cargo.toml",
        repo / "dist-workspace.toml",
    ]
    snapshots = [file.read_bytes() for file in files]
    try:
        yield list(zip(files, snapshots))
    finally:
        for file, snapshot in zip(files, snapshots):
            file.write_bytes(snapshot)


def native_floor(target):
    if target.endswith("-linux-gnu"):
        assert platform.machine() == "x86_64"
        assert platform.release().startswith("6.8.0-"), platform.release()
        assert os.confstr("CS_GNU_LIBC_VERSION") == "glibc 2.35"
    elif target.endswith("-darwin"):
        assert platform.machine() == "arm64"
        assert platform.mac_ver()[0] == FLOORS[target], platform.mac_ver()
    else:
        assert platform.machine().upper() == "AMD64"
        version = sys.getwindowsversion()
        assert f"{version.major}.{version.minor}.{version.build}" == FLOORS[target], version


def archive_member(archive, target):
    executable = "scriptorium.exe" if target.endswith("-msvc") else "scriptorium"
    if target.endswith("-msvc"):
        with zipfile.ZipFile(archive) as contents:
            (member,) = [name for name in contents.namelist() if name.split("/")[-1] == executable]
            return member, contents.read(member)
    with tarfile.open(archive, "r:gz") as contents:
        (member,) = [name for name in contents.getnames() if name.split("/")[-1] == executable]
        with contents.extractfile(member) as stream:
            return member, stream.read()


def build(dist, repo, target, scratch, key, api, assets):
    env = os.environ.copy()
    env.update(
        SCRIPTORIUM_STAGING_PUBLIC_KEY=b64encode(key.public_key().public_bytes_raw()).decode(),
        SCRIPTORIUM_STAGING_API_PORT=str(api.port),
        SCRIPTORIUM_STAGING_ASSET_PORT=str(assets.port),
    )
    native = "zip" if target.endswith("-msvc") else "tar.gz"
    basename = f"scriptorium-cli-{target}.{native}"
    distrib = repo / "target" / "distrib"
    wrapper = repo / "crates/scriptorium/tests/wrap-dist-installers.py"
    staged = {}
    with stage_checkout(repo) as originals:
        for version in (OLD, NEW):
            for file, original in originals:
                if file.name == "dist-workspace.toml":
                    config = original.decode().replace(
                        'hosting = ["github"]',
                        'hosting = ["simple"]\n'
                        f'simple-download-url = "http://127.0.0.1:{assets.port}/install/{version}"\n'
                        'features = ["staging-update"]',
                    )
                    file.write_text(config, encoding="utf-8")
                else:
                    file.write_bytes(original.replace(b"1.0.0-rc.1", version.encode()))
            artifact_root = scratch / version
            artifact_root.mkdir()
            for mode in ("local", "global"):
                log = artifact_root / f"dist-{mode}.log"
                with log.open("w", encoding="utf-8") as output:
                    subprocess.run(
                        [str(dist), "build", "--artifacts", mode, "--target", target],
                        cwd=repo, env=env, stdout=output, stderr=subprocess.STDOUT,
                        check=True, timeout=2400,
                    )
            shutil.copyfile(distrib / basename, artifact_root / basename)
            for name in ("scriptorium-cli-installer.sh", "scriptorium-cli-installer.ps1", "scriptorium.rb"):
                shutil.copyfile(distrib / name, artifact_root / name)
            invoke([sys.executable, wrapper, artifact_root], cwd=scratch)
            with (artifact_root / basename).open("rb") as stream:
                expected = hashlib.file_digest(stream, "sha256").hexdigest()
            assert (distrib / (basename + ".sha256")).read_text().split()[0] == expected
            staged[version] = artifact_root
    return staged, basename


def serve_release(api, assets, key, archive, target, version, *, edit=None, signature=True,
                  redirect=False, overwrite=None):
    member, executable = archive_member(archive, target)
    data = archive.read_bytes()
    statement = {
        "schema": 1, "repo": REPO, "channel": "stable", "tag": "v" + version,
        "version": version,
        "expires": (datetime.now(timezone.utc) + timedelta(hours=2)).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "targets": [{
            "triple": target, "min_os": FLOORS[target], "asset": archive.name,
            "bytes": len(data), "sha256": digest(data), "executable": member,
            "exe_bytes": len(executable), "exe_sha256": digest(executable),
        }],
    }
    if edit:
        edit(statement)
    manifest = json.dumps(statement, separators=(",", ":")).encode()
    raw_signature = key.sign(manifest) if signature else b"0" * 64
    paths = [MANIFEST_NAME, f"{MANIFEST_NAME}.sig", archive.name]
    response = {
        "tag_name": "v" + version, "draft": False, "prerelease": False,
        "assets": [{"name": name, "id": index, "state": "uploaded",
                    "browser_download_url": "http://invalid.invalid/ignored"}
                   for index, name in enumerate(paths, 1)],
    }
    api.serve(STABLE, json.dumps(response).encode())
    for index, body in enumerate((manifest, raw_signature, overwrite if overwrite is not None else data), 1):
        route = f"/repos/{REPO}/releases/assets/{index}"
        if redirect:
            api.serve(route, b"", status=302, Location=f"http://127.0.0.1:{assets.port}/{index}")
            assets.serve(f"/{index}", body)
        else:
            api.serve(route, body)
    return manifest, raw_signature, response


def install(target, paths, basename, assets, version, root):
    root.mkdir()
    artifact = (paths[version] / basename).read_bytes()
    assets.serve(f"/install/{version}/{basename}", artifact)
    env = os.environ.copy()
    for key in list(env):
        if key.startswith(("SCRIPTORIUM_CLI_", "INSTALLER_", "CARGO_DIST_")):
            del env[key]
    env.update(
        HOME=str(root), USERPROFILE=str(root), CARGO_HOME=str(root / "absent-cargo"),
        SCRIPTORIUM_CLI_INSTALL_DIR=str(root / "installed"),
        SCRIPTORIUM_CLI_NO_MODIFY_PATH="1",
    )
    windows = target.endswith("-msvc")
    if windows:
        # Keep the fixture private even when the runner's temp parent has inherited Users grants.
        command = [
            "pwsh", "-NoProfile", "-File", paths[version] / "scriptorium-cli-installer.ps1",
        ]
    else:
        command = ["sh", paths[version] / "scriptorium-cli-installer.sh"]
    invoke(command, cwd=root, env=env)
    binary = root / "installed" / ("scriptorium.exe" if windows else "scriptorium")
    actual, record = pair(binary)
    receipt = json.loads(record)
    assert receipt["sha256"] == actual
    assert receipt["target"] == target
    assert receipt["version"] == version
    assert receipt["repo"] == REPO
    assert Path(receipt["path"]).resolve() == binary.resolve()
    return binary, env


def run_cases(target, scratch, paths, basename, key, api, assets, evidence):
    receipts = []
    windows = target.endswith("-msvc")
    binary, env = install(target, paths, basename, assets, OLD, scratch / "installed-case")
    original = pair(binary)
    archive = paths[NEW] / basename
    root = binary.parent.parent

    def call(*args, expected=0):
        return invoke([binary, *args], cwd=root, env=env, expected=expected, lines=receipts)

    def failed(*, changes=None, **options):
        _, _, discovery = serve_release(api, assets, key, archive, target, NEW, **options)
        if changes:
            changes(discovery)
            api.serve(STABLE, json.dumps(discovery).encode())
        call("self", "update", expected=1)
        assert pair(binary) == original

    before = len(api.requests)
    assert call("--version").stdout.strip() == f"scriptorium {OLD}"
    assert len(api.requests) == before
    for changes in (
        lambda discovery: discovery.update(draft=True),
        lambda discovery: discovery.update(prerelease=True),
        lambda discovery: discovery.update(tag_name="1.0.1"),
        lambda discovery: discovery.update(tag_name="v01.0.1"),
        lambda discovery: discovery.update(tag_name="v1.0.1+build"),
        lambda discovery: discovery["assets"].append(dict(discovery["assets"][0])),
    ):
        failed(changes=changes)
    failed(signature=False)
    failed(edit=lambda manifest: manifest.update(expires="2000-01-01T00:00:00Z"))
    failed(edit=lambda manifest: manifest.update(tag="v1.0.2"))
    failed(edit=lambda manifest: manifest.update(targets=[]))
    failed(edit=lambda manifest: manifest["targets"][0].update(min_os="999.0"))
    failed(overwrite=b"wrong")
    failed(overwrite=b"wrong", edit=lambda manifest: manifest["targets"][0].update(bytes=5))

    manifest, signature, discovery = serve_release(
        api, assets, key, archive, target, NEW, redirect=True
    )
    (evidence / "manifest.json").write_bytes(manifest)
    (evidence / "manifest.sig").write_bytes(signature)
    (evidence / "fixture-public-key").write_bytes(key.public_key().public_bytes_raw())
    (evidence / "initial-receipt.json").write_bytes(original[1])
    (evidence / "discovery.json").write_text(json.dumps(discovery), encoding="utf-8")

    call("self", "update", expected=3 if windows else 0)
    if windows:
        import time

        deadline = time.monotonic() + 30
        outcome = binary.parent / ".scriptorium-update-result.json"
        while not outcome.exists() and time.monotonic() < deadline:
            time.sleep(0.1)
        assert outcome.exists(), "Windows helper did not persist its outcome"
        # Ensure the helper released its lock by waiting through CLI status 3.
        before = len(api.requests)
        call("self", "update")
        assert len(api.requests) == before

    assert call("--version").stdout.strip() == f"scriptorium {NEW}"
    installed = pair(binary)
    assert installed[0] == digest(archive_member(archive, target)[1])
    assert json.loads(installed[1])["version"] == NEW
    (evidence / "updated-receipt.json").write_bytes(installed[1])
    call("self", "update")
    assert pair(binary) == installed
    serve_release(api, assets, key, paths[OLD] / basename, target, OLD)
    call("self", "update", expected=1)
    assert pair(binary) == installed
    (evidence / "commands.json").write_text(json.dumps(receipts, indent=2), encoding="utf-8")
    (evidence / "api-requests.json").write_text(json.dumps(api.requests, indent=2), encoding="utf-8")


def main():
    dist = Path(sys.argv[1]).resolve()
    target = sys.argv[2]
    evidence = Path(sys.argv[3]).resolve()
    evidence.mkdir(parents=True, exist_ok=True)
    native_floor(target)
    repo = Path.cwd()
    key = Ed25519PrivateKey.generate()
    with tempfile.TemporaryDirectory(prefix="scriptorium-stage-") as work, Service() as api, Service() as assets:
        scratch = Path(work).resolve()
        os.chmod(scratch, 0o700)
        paths, basename = build(dist, repo, target, scratch, key, api, assets)
        try:
            run_cases(target, scratch, paths, basename, key, api, assets, evidence)
        finally:
            for version, artifacts in paths.items():
                shutil.copytree(artifacts, evidence / version)


if __name__ == "__main__":
    main()
