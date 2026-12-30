"""Build two stable dist artifacts and exercise the installed updater."""

from base64 import b64encode
from contextlib import contextmanager
from datetime import datetime, timedelta, timezone
import hashlib
import io
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import platform
import signal
import shutil
import subprocess
import sys
import tarfile
import tempfile
from threading import Thread
import time
import zipfile
import warnings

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
    try:
        child = subprocess.run(command, cwd=cwd, env=env, text=True, stdin=subprocess.DEVNULL,
                               capture_output=True, timeout=180)
    except subprocess.TimeoutExpired as timeout:
        if lines is not None:
            lines.append({"verb": command[1:], "status": "timeout",
                          "stdout": (timeout.stdout or b"").decode(errors="replace"),
                          "stderr": (timeout.stderr or b"").decode(errors="replace")})
        raise
    if lines is not None:
        lines.append({"verb": command[1:], "status": child.returncode,
                      "stdout": child.stdout, "stderr": child.stderr})
    if child.returncode != expected:
        raise AssertionError(f"Expected {expected}, got {child.returncode}\n{child.stdout}\n{child.stderr}")
    return child


class Transcript(list):
    def __init__(self, path):
        super().__init__()
        self.path = path

    def append(self, item):
        super().append(item)
        with self.path.open("a", encoding="utf-8") as file:
            file.write(json.dumps(item, ensure_ascii=False) + "\n")


class Service:
    def __init__(self, transcript):
        self.routes = {}
        self.requests = Transcript(transcript)

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def do_GET(handler):
                self.requests.append((handler.path, handler.headers.get("Accept")))
                assert handler.headers.get("Authorization") is None
                assert handler.headers.get("Cookie") is None
                code, payload, headers = self.routes.get(handler.path, (404, b"", {}))
                handler.send_response(code)
                if "Content-Length" not in headers:
                    handler.send_header("Content-Length", str(len(payload)))
                for name, value in headers.items():
                    if name != "Delay":
                        handler.send_header(name, value)
                handler.end_headers()
                if "Delay" in headers:
                    time.sleep(float(headers["Delay"]))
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


def malformed_archive(target, member, executable, fault):
    if fault == "format":
        return b"not an executable archive"
    payload = executable if fault != "executable-digest" else bytes([executable[0] ^ 1]) + executable[1:]
    destination = io.BytesIO()
    if target.endswith("-msvc"):
        with zipfile.ZipFile(destination, "w", compression=zipfile.ZIP_DEFLATED) as output:
            output.writestr(member, payload)
            if fault == "traversal":
                output.writestr("../escape", b"unsafe path")
            elif fault == "link":
                entry = zipfile.ZipInfo("archive-link")
                entry.create_system = 3
                entry.external_attr = 0o120777 << 16
                output.writestr(entry, member)
            elif fault == "duplicate":
                with warnings.catch_warnings():
                    warnings.simplefilter("ignore", UserWarning)
                    output.writestr(member, payload)
    else:
        with tarfile.open(fileobj=destination, mode="w:gz") as output:
            entry = tarfile.TarInfo(member)
            entry.size = len(payload)
            output.addfile(entry, io.BytesIO(payload))
            if fault in ("traversal", "duplicate"):
                entry.name = "../escape" if fault == "traversal" else member
                output.addfile(entry, io.BytesIO(payload))
            elif fault == "link":
                link = tarfile.TarInfo("archive-link")
                link.type = tarfile.SYMTYPE
                link.linkname = member
                output.addfile(link)
    return destination.getvalue()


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


def build(dist, repo, target, evidence, key, api, assets):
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
    candidate = evidence / "candidate"
    candidate.mkdir()
    shutil.copyfile(distrib / basename, candidate / basename)
    staged["candidate"] = candidate
    variants = [
        (OLD, OLD, key, api, assets),
        (NEW, NEW, key, api, assets),
        ("foreign-key", OLD, Ed25519PrivateKey.generate(), api, assets),
        ("foreign-origin", OLD, key, assets, api),
    ]
    (distrib / f"{target}-dist-manifest.json").unlink(missing_ok=True)
    with stage_checkout(repo) as originals:
        for label, version, signing_key, origin, redirect in variants:
            env.update(
                SCRIPTORIUM_STAGING_PUBLIC_KEY=b64encode(signing_key.public_key().public_bytes_raw()).decode(),
                SCRIPTORIUM_STAGING_API_PORT=str(origin.port),
                SCRIPTORIUM_STAGING_ASSET_PORT=str(redirect.port),
            )
            for file, original in originals:
                if file.name == "dist-workspace.toml":
                    config = original.decode().replace("\r\n", "\n").replace(
                        'hosting = ["github"]',
                        'hosting = ["simple", "github"]\n'
                        f'simple-download-url = "http://127.0.0.1:{assets.port}/install/{version}"\n'
                        'features = ["staging-update"]',
                    )
                    file.write_bytes(config.encode("utf-8"))
                else:
                    from dist_profile import staging_version
                    file.write_bytes(staging_version(file, original, version))
            artifact_root = evidence / label
            artifact_root.mkdir()
            manifest = artifact_root / "local-dist-manifest.json"
            with (artifact_root / "dist-local.log").open("w", encoding="utf-8") as log, manifest.open(
                "w", encoding="utf-8"
            ) as output:
                subprocess.run(
                    [str(dist), "build", "--artifacts", "local", "--target", target,
                     "--output-format", "json", "--no-local-paths"],
                    cwd=repo, env=env, stdout=output, stderr=log, check=True, timeout=2400,
                )
            if label == version:
                shutil.copyfile(manifest, distrib / f"{target}-dist-manifest.json")
                with (artifact_root / "dist-global.log").open("w", encoding="utf-8") as log:
                    subprocess.run(
                        [str(dist), "build", "--artifacts", "global"],
                        cwd=repo, env=env, stdout=log, stderr=subprocess.STDOUT,
                        check=True, timeout=300,
                    )
                (distrib / f"{target}-dist-manifest.json").unlink()
            shutil.copyfile(distrib / basename, artifact_root / basename)
            checksum_name = basename + ".sha256"
            shutil.copyfile(distrib / checksum_name, artifact_root / checksum_name)
            if label == version:
                for name in ("scriptorium-cli-installer.sh", "scriptorium-cli-installer.ps1", "scriptorium.rb"):
                    destination = artifact_root / name
                    shutil.copyfile(distrib / name, destination)
                    if destination.suffix in (".sh", ".ps1"):
                        # dist requires GitHub hosting metadata, even here. Pin
                        # its fallback to the same loopback server at generation
                        # time so a failed staging download cannot leave the fixture.
                        source = destination.read_text(encoding="utf-8")
                        github = f"https://github.com/{REPO}/releases/download/v{version}"
                        loopback = f"http://127.0.0.1:{assets.port}/install/{version}"
                        assert github in source and loopback in source, name
                        destination.write_text(source.replace(github, loopback), encoding="utf-8")
                invoke([sys.executable, wrapper, artifact_root], cwd=evidence)
            with (artifact_root / basename).open("rb") as stream:
                expected = hashlib.file_digest(stream, "sha256").hexdigest()
            assert (distrib / (basename + ".sha256")).read_text().split()[0] == expected
            staged[label] = artifact_root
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


def windows_user_sid(root):
    import csv

    raw = invoke(["whoami", "/user", "/fo", "csv", "/nh"], cwd=root).stdout
    return next(csv.reader(raw.splitlines()))[1]


def private_windows_root(root):
    user = windows_user_sid(root)
    # Replace the entire inherited DACL. Removing inheritance with icacls
    # alone can leave unrelated explicit grants on a runner-created directory.
    command = (
        "$ErrorActionPreference = 'Stop'; "
        "$acl = [Security.AccessControl.DirectorySecurity]::new(); "
        "$acl.SetSecurityDescriptorSddlForm($env:SCRIPTORIUM_FIXTURE_SDDL); "
        "Set-Acl -LiteralPath $env:SCRIPTORIUM_FIXTURE_ACL_ROOT -AclObject $acl"
    )
    sddl = f"O:{user}D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{user})"
    invoke(["pwsh", "-NoProfile", "-Command", command], cwd=root,
           env=dict(os.environ, SCRIPTORIUM_FIXTURE_SDDL=sddl,
                    SCRIPTORIUM_FIXTURE_ACL_ROOT=str(root)))
    return user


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
        private_windows_root(root)
        command = [
            "pwsh", "-NoProfile", "-File", paths[version] / "scriptorium-cli-installer.ps1",
        ]
    else:
        command = ["sh", paths[version] / "scriptorium-cli-installer.sh"]
    invoke(command, cwd=root, env=env)
    binary = root / "installed" / ("scriptorium.exe" if windows else "scriptorium")
    actual, record = pair(binary)
    if windows:
        inventory = {
            path.name: invoke(["icacls", path], cwd=root).stdout
            for path in (root, binary.parent, binary, binary.with_name(RECEIPT))
        }
        Transcript(assets.requests.path.with_name("installer-acls.jsonl")).append(
            {"fixture": root.name, "inventory": inventory}
        )
    receipt = json.loads(record)
    Transcript(assets.requests.path.with_name("installer-receipts.jsonl")).append({
        "recorded": b64encode(record).decode("ascii"),
        "installedExecutable": str(binary),
        "installedSha256": actual,
    })
    assert receipt["sha256"] == actual
    assert receipt["target"] == target
    assert receipt["version"] == version
    assert receipt["repo"] == REPO
    recorded_path = Path(receipt["path"])
    assert recorded_path.is_absolute()
    # Rust retains a Windows extended-length path prefix. Compare the
    # filesystem entry rather than Python's presentation of that prefix.
    assert recorded_path.samefile(binary), (str(recorded_path), str(binary))
    return binary, env


def custom_cargo_case(binary, env, root, windows, original, api, assets, receipts):
    # A detected Cargo outside bin supplies no installation root. Use the
    # signed installer image so a missing release key cannot mask the result.
    custom = root / "custom"
    custom.mkdir()
    cargo_tool = custom / ("cargo.exe" if windows else "cargo")
    cargo_tool.write_bytes(b"synthetic Cargo path")
    cargo_tool.chmod(0o700)
    isolated = {name: value for name, value in env.items()
                if name.upper() not in ("PATH", "CARGO_HOME", "CARGO_INSTALL_ROOT",
                                        "HOMEBREW_PREFIX", "HOMEBREW_CELLAR")}
    default = root / ".cargo"
    configured = root / "unrelated-cargo"
    assert not default.exists()
    configured.mkdir()
    for label, settings in (
        ("missing-root", {}),
        ("empty-default-root", {}),
        ("empty-configured-root", {"CARGO_INSTALL_ROOT": str(configured)}),
    ):
        if label == "empty-default-root":
            default.mkdir()
        request_counts = (len(api.requests), len(assets.requests))
        result = invoke([binary, "self", "update"], cwd=root,
                        env=dict(isolated, PATH=str(custom), **settings),
                        expected=2, lines=receipts)
        assert "Package ownership is unknown" in result.stderr, (label, result.stderr)
        assert "Replace it manually" in result.stderr, (label, result.stderr)
        assert (len(api.requests), len(assets.requests)) == request_counts, label
        assert pair(binary) == original, label
        if label == "empty-default-root":
            default.rmdir()
        print(f"Signed Cargo ownership: {label} refused before network")

    # With the same valid receipt and no managers, the signed update succeeds.
    configured.rmdir()
    return dict(isolated, PATH="")


def run_cases(target, scratch, paths, basename, key, api, assets, evidence):
    receipts = Transcript(evidence / "commands.jsonl")
    windows = target.endswith("-msvc")
    binary, env = install(target, paths, basename, assets, OLD, scratch / "installed-case")
    original = pair(binary)
    archive = paths[NEW] / basename
    root = binary.parent.parent

    def call(*args, expected=0):
        return invoke([binary, *args], cwd=root, env=env, expected=expected, lines=receipts)

    def failed(*, changes=None, route=None, discovery_only=False, before_archive=False, **options):
        _, _, discovery = serve_release(api, assets, key, archive, target, NEW, **options)
        if changes:
            changes(discovery)
            api.serve(STABLE, json.dumps(discovery).encode())
        if route:
            route()
        before = len(api.requests)
        call("self", "update", expected=1)
        assert pair(binary) == original
        used = api.requests[before:]
        assert used[0][0] == STABLE
        assert all(path == STABLE or path.startswith(f"/repos/{REPO}/releases/assets/") for path, _ in used)
        if discovery_only:
            assert len(used) == 1, used
        if before_archive:
            assert len(used) == 3, used
            assert [path.rsplit("/", 1)[-1] for path, _ in used[1:]] == ["1", "2"], used

    before = len(api.requests)
    assert call("--version").stdout.strip() == f"scriptorium {OLD}"
    assert len(api.requests) == before
    for changes in (
        lambda discovery: discovery.update(draft=True),
        lambda discovery: discovery.update(prerelease=True),
        lambda discovery: discovery.update(tag_name="1.0.1"),
        lambda discovery: discovery.update(tag_name="v01.0.1"),
        lambda discovery: discovery.update(tag_name="v1.0.1+build"),
        lambda discovery: discovery.update(tag_name="v1.0.1-rc.1"),
        lambda discovery: discovery.update(tag_name=False),
        lambda discovery: discovery.update(prerelease="false"),
        lambda discovery: discovery.pop("draft"),
        lambda discovery: discovery.update(assets={}),
        lambda discovery: discovery["assets"][0].update(id=0),
        lambda discovery: discovery["assets"][0].update(id="1"),
        lambda discovery: discovery["assets"].append(dict(discovery["assets"][0])),
        lambda discovery: discovery["assets"][0].update(id=discovery["assets"][1]["id"]),
        lambda discovery: discovery["assets"][0].update(name=discovery["assets"][1]["name"]),
    ):
        failed(changes=changes, discovery_only=True)
    for payload in (b"{", b'{"draft":false,"draft":true}', b"x" * (4 * 1024 * 1024 + 1)):
        failed(route=lambda: api.serve(STABLE, payload), discovery_only=True)
    failed(route=lambda: api.serve(STABLE, b"", status=302,
                                  Location=f"http://127.0.0.1:{assets.port}/latest"),
           discovery_only=True)
    api.serve(f"/repos/{REPO}/releases/tags/v{OLD}",
              json.dumps({"tag_name": "v" + OLD, "assets": [{"name": basename, "id": 99}]}).encode())
    api.serve(f"/repos/{REPO}/releases/assets/99", (paths[OLD] / basename).read_bytes())
    request_count = len(api.requests)
    serve_release(api, assets, key, paths[OLD] / basename, target, OLD,
                  edit=lambda manifest: manifest.update(expires="2000-01-01T00:00:00Z"))
    call("self", "update", expected=1)
    assert pair(binary) == original
    assert len(api.requests) == request_count + 3
    for minimum in ("6..8", "6.8x", "6.4294967296", "6.8.0+local"):
        failed(edit=lambda manifest: manifest["targets"][0].update(min_os=minimum))
    for edit in (
        lambda manifest: manifest.update(repo="example/other"),
        lambda manifest: manifest.update(schema=2),
        lambda manifest: manifest.update(channel="nightly"),
        lambda manifest: manifest.update(expires="2026-01-01T00:00:00+00:00"),
        lambda manifest: manifest["targets"].append(dict(manifest["targets"][0])),
        lambda manifest: manifest["targets"][0].update(executable="../scriptorium"),
        lambda manifest: manifest["targets"][0].update(bytes=512 * 1024 * 1024 + 1),
    ):
        failed(edit=edit)
    failed(changes=lambda discovery: discovery["assets"].pop(0), discovery_only=True)
    failed(changes=lambda discovery: discovery["assets"].pop())
    failed(signature=False)
    failed(route=lambda: api.serve(
        f"/repos/{REPO}/releases/assets/2",
        Ed25519PrivateKey.generate().sign(api.routes[f"/repos/{REPO}/releases/assets/1"][1]),
    ))
    failed(edit=lambda manifest: manifest.update(expires="2000-01-01T00:00:00Z"))
    failed(edit=lambda manifest: manifest.update(tag="v1.0.2"))
    failed(edit=lambda manifest: manifest.update(targets=[]), before_archive=True)
    failed(edit=lambda manifest: manifest["targets"][0].update(min_os="999.0"), before_archive=True)
    failed(overwrite=b"wrong")
    failed(overwrite=b"wrong", edit=lambda manifest: manifest["targets"][0].update(bytes=5))
    member, executable = archive_member(archive, target)
    for fault in ("format", "traversal", "link", "duplicate", "executable-digest"):
        variant = malformed_archive(target, member, executable, fault)
        try:
            failed(overwrite=variant, edit=lambda manifest: manifest["targets"][0].update(
                bytes=len(variant), sha256=digest(variant)
            ))
        except AssertionError as error:
            error.add_note(f"Signed archive fault: {fault}")
            raise
        assert not (root / "escape").exists(), fault
    manifest_route = f"/repos/{REPO}/releases/assets/1"
    signature_route = f"/repos/{REPO}/releases/assets/2"
    archive_route = f"/repos/{REPO}/releases/assets/3"

    def replace_signed_manifest(transform):
        body = transform(api.routes[manifest_route][1])
        api.serve(manifest_route, body)
        api.serve(signature_route, key.sign(body))

    for transform in (
        lambda body: b'{"schema":1,' + body[1:],
        lambda body: body.replace(b'"min_os":', b'"min_os":"0","min_os":', 1),
        lambda body: b'{"unknown":0,' + body[1:],
        lambda body: body.replace(b'"stable"', b'"\xff"', 1),
    ):
        failed(route=lambda: replace_signed_manifest(transform), before_archive=True)

    failed(route=lambda: api.serve(manifest_route, b"", status=404))
    failed(route=lambda: api.serve(signature_route, b"x" * 65))
    failed(route=lambda: api.serve(signature_route, b"x" * 63))
    failed(route=lambda: api.serve(manifest_route, b"x" * (1024 * 1024 + 1)))
    failed(route=lambda: api.serve(archive_route, b"x", **{"Content-Length": "1048576"}))
    failed(route=lambda: api.serve(archive_route, b"x", Delay="33"))

    def substitute_archive_and_checksums():
        substitute = b"substituted archive and checksums"
        claim = json.loads(api.routes[manifest_route][1])
        claim["targets"][0].update(bytes=len(substitute), sha256=digest(substitute))
        api.serve(manifest_route, json.dumps(claim).encode())
        api.serve(archive_route, substitute)

    failed(route=substitute_archive_and_checksums)
    for destination in (
        f"https://127.0.0.1:{assets.port}/archive",
        f"http://127.0.0.1:{api.port}/archive",
        f"http://user@127.0.0.1:{assets.port}/archive",
    ):
        failed(route=lambda: api.serve(archive_route, b"", status=302, Location=destination))

    def chain():
        api.serve(archive_route, b"", status=302, Location=f"http://127.0.0.1:{assets.port}/chain")
        assets.serve("/chain", b"", status=302, Location=f"http://127.0.0.1:{assets.port}/3")
    failed(route=chain)

    record = binary.parent / RECEIPT
    for field, value in (("version", NEW), ("target", "false-target"), ("sha256", "0" * 64)):
        false_receipt = json.loads(original[1])
        false_receipt[field] = value
        record.write_text(json.dumps(false_receipt), encoding="utf-8")
        request_count = len(api.requests)
        call("self", "update", expected=2)
        assert len(api.requests) == request_count
        assert json.loads(record.read_bytes()) == false_receipt
    record.write_bytes(original[1])

    cargo = root / "cargo-only-record"
    cargo_bin = cargo / "bin"
    cargo_bin.mkdir(parents=True)
    cargo_image = cargo_bin / binary.name
    shutil.copy2(binary, cargo_image)
    manager_receipt = json.loads(original[1])
    manager_receipt["path"] = str(cargo_image.resolve())
    (cargo_bin / RECEIPT).write_text(json.dumps(manager_receipt), encoding="utf-8")
    (cargo / ".crates2.json").write_text(json.dumps(
        {"installs": {f"scriptorium-cli {OLD} (test)": {"bins": [binary.name]}}}
    ), encoding="utf-8")
    request_counts = (len(api.requests), len(assets.requests))
    managed_pair = pair(cargo_image)
    manager_env = dict(env, PATH="", CARGO_INSTALL_ROOT=str(cargo))
    inventory = cargo / ".crates2.json"
    modern = inventory.read_bytes()
    legacy = cargo / ".crates.toml"

    def check_cargo_inventory(label, *, managed, path=""):
        result = invoke([cargo_image, "self", "update"], cwd=root,
                        env=dict(manager_env, PATH=path), expected=2, lines=receipts)
        if managed:
            expected = ("Cargo owns this executable. Run cargo install --locked "
                        "--path crates/scriptorium from the repository root "
                        "(use the same root if customized).")
            assert expected in result.stderr, result.stderr
            assert "cargo install --locked scriptorium-cli" not in result.stderr
        else:
            assert "Package ownership is unknown" in result.stderr, result.stderr
            assert "Replace it manually" in result.stderr, result.stderr
        assert (len(api.requests), len(assets.requests)) == request_counts, label
        assert pair(cargo_image) == managed_pair, label
        print(f"Signed Cargo ownership: {label} refused before network")

    check_cargo_inventory("modern record without tool", managed=True)
    custom_tool = cargo / ("cargo.exe" if windows else "cargo")
    custom_tool.write_bytes(b"synthetic Cargo path")
    custom_tool.chmod(0o700)
    check_cargo_inventory("modern record with non-bin tool", managed=True, path=str(cargo))
    legacy.write_text(f'[v1]\n"scriptorium-cli {OLD} (test)" = ["{binary.name}"]\n',
                      encoding="utf-8")
    check_cargo_inventory("agreeing inventories without tool", managed=True)
    inventory.unlink()
    check_cargo_inventory("legacy record without tool", managed=True)
    inventory.write_text('{"installs": {}}', encoding="utf-8")
    check_cargo_inventory("conflicting inventories without tool", managed=False)
    legacy.unlink()
    inventory.write_bytes(modern)

    def unreadable_inventory():
        try:
            inventory.read_bytes()
        except PermissionError:
            pass
        else:
            raise AssertionError("The test install inventory is readable.")
        check_cargo_inventory("unreadable inventory", managed=False)

    if windows:
        with windows_file_without_delete_share(inventory):
            unreadable_inventory()
    else:
        inventory.chmod(0)
        try:
            unreadable_inventory()
        finally:
            inventory.chmod(0o600)

    request_count = len(api.requests)
    unknown = root / "unknown"
    unknown.mkdir()
    if windows:
        private_windows_root(unknown)
    unknown_image = unknown / binary.name
    shutil.copy2(binary, unknown_image)
    invoke([unknown_image, "self", "update"], cwd=root, env=env, expected=2, lines=receipts)
    assert len(api.requests) == request_count
    assert not (unknown / RECEIPT).exists()

    manifest, signature, discovery = serve_release(
        api, assets, key, archive, target, NEW, redirect=True
    )
    (evidence / "manifest.json").write_bytes(manifest)
    (evidence / "manifest.sig").write_bytes(signature)
    (evidence / "fixture-public-key").write_bytes(key.public_key().public_bytes_raw())
    (evidence / "initial-receipt.json").write_bytes(original[1])
    (evidence / "discovery.json").write_text(json.dumps(discovery), encoding="utf-8")

    env = custom_cargo_case(binary, env, root, windows, original, api, assets, receipts)
    call("self", "update", expected=3 if windows else 0)
    if windows:
        deadline = time.monotonic() + 30
        outcome = binary.parent / ".scriptorium-update-result.json"
        while not outcome.exists() and time.monotonic() < deadline:
            time.sleep(0.1)
        assert outcome.exists(), "Windows helper did not persist its outcome"
        # Ensure the helper released its lock by waiting through CLI status 3.
        before = len(api.requests)
        settled = with_handoff(binary, ["self", "update"], root, env)
        assert settled.returncode == 0, settled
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
    installer_cases(target, scratch, paths, basename, assets, evidence)
    (evidence / "commands.json").write_text(json.dumps(receipts, indent=2), encoding="utf-8")
    (evidence / "api-requests.json").write_text(json.dumps(api.requests, indent=2), encoding="utf-8")


def installer_cases(target, scratch, paths, basename, assets, evidence):
    lines = Transcript(evidence / "installer-transitions.jsonl")
    windows = target.endswith("-msvc")
    root = scratch / "reinstall"
    binary, env = install(target, paths, basename, assets, NEW, root)
    new_pair = pair(binary)
    if windows:
        args = ["pwsh", "-NoProfile", "-File", paths[OLD] / "scriptorium-cli-installer.ps1"]
    else:
        args = ["sh", paths[OLD] / "scriptorium-cli-installer.sh"]
    old_data = (paths[OLD] / basename).read_bytes()
    route = f"/install/{OLD}/{basename}"
    assets.serve(route, old_data)
    invoke(args, cwd=root, env=env, expected=1, lines=lines)
    assert pair(binary) == new_pair

    shutil.rmtree(binary.parent)
    assets.serve(route, old_data[:64], **{"Content-Length": str(len(old_data))})
    invoke(args, cwd=root, env=env, expected=1, lines=lines)
    assert not binary.exists() and not binary.with_name(RECEIPT).exists()
    assets.serve(route, old_data)

    # A manually unpacked executable at the destination is also protected.
    binary.parent.mkdir(exist_ok=True)
    _, old_image = archive_member(paths[OLD] / basename, target)
    binary.write_bytes(old_image)
    binary.chmod(0o700)
    before = digest(binary.read_bytes())
    invoke(args, cwd=root, env=env, expected=1, lines=lines)
    assert not binary.with_name(RECEIPT).exists()
    assert digest(binary.read_bytes()) == before

    # An explicit removal followed by a verified reinstall resets the floor.
    shutil.rmtree(binary.parent)
    invoke(args, cwd=root, env=env, lines=lines)
    installed = pair(binary)
    assert installed[0] == digest(old_image)
    assert json.loads(installed[1])["version"] == OLD
    shutil.rmtree(binary.parent)
    assert not binary.exists()


def arrive(marker, child, seconds=45):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if marker.is_file():
            value = marker.read_text(encoding="ascii")
            if value.isdecimal():
                return int(value)
        if child.poll() not in (None, 3):
            stdout, stderr = child.communicate()
            raise AssertionError(f"Updater ended before crash checkpoint: {stdout} {stderr}")
        time.sleep(0.05)
    detail = f"{marker.parent.name}/{marker.name}, initiating status {child.poll()}"
    if child.returncode == 3:
        try:
            _, stderr = child.communicate(timeout=1)
        except subprocess.TimeoutExpired:
            detail += ", helper output still open"
        else:
            detail += f", handoff diagnostics: {stderr}"
    raise AssertionError(f"Updater did not reach checkpoint {detail}")


def kill_at(binary, argv, cwd, env, checkpoint):
    marker = cwd / checkpoint
    event_env = dict(env, SCRIPTORIUM_STAGING_PAUSE=checkpoint, SCRIPTORIUM_STAGING_PAUSE_FILE=str(marker))
    with subprocess.Popen(
        [str(binary), *argv], cwd=cwd, env=event_env,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    ) as child:
        try:
            pid = arrive(marker, child)
            if pid == child.pid:
                child.kill()
            else:
                wait_for_windows_helper_exit(pid, terminate=True)
            stdout, stderr = child.communicate(timeout=10)
        finally:
            if child.poll() is None:
                child.kill()
        return dict(checkpoint=checkpoint, initiatingStatus=child.returncode,
                    helperWasTerminated=pid != child.pid, stdout=stdout, stderr=stderr)


def with_handoff(binary, args, cwd, env, *, statuses=None):
    deadline = time.monotonic() + 40
    while time.monotonic() < deadline:
        process = subprocess.run([str(binary), *args], cwd=cwd, env=env, text=True,
                                 capture_output=True, timeout=35)
        if statuses is not None:
            statuses.append(process.returncode)
        if process.returncode != 3:
            return process
        time.sleep(0.1)
    raise AssertionError("Windows helper handoff did not settle")


def replace_fixture_image(binary, data):
    temporary = binary.with_name("fixture-replacement")
    temporary.write_bytes(data)
    temporary.chmod(0o700)
    if os.name == "nt":
        sid = windows_user_sid(binary.parent)
        invoke(["icacls", temporary, "/setowner", f"*{sid}"], cwd=binary.parent)
    os.replace(temporary, binary)


def binding_cases(target, scratch, paths, basename, key, api, assets, evidence):
    transcripts = Transcript(evidence / "profile-binding.jsonl")
    windows = target.endswith("-msvc")
    alternatives = {
        label: archive_member(paths[label] / basename, target)[1]
        for label in ("candidate", "foreign-key", "foreign-origin")
    }
    states = ["journal"] + (["live-handoff", "saved-outcome"] if windows else [])
    for state in states:
        root = scratch / f"binding-{state}"
        binary, env = install(target, paths, basename, assets, OLD, root)
        serve_release(api, assets, key, paths[NEW] / basename, target, NEW)
        helper_pid = None
        if state == "journal":
            transcripts.append(kill_at(binary, ["self", "update"], root, env, "after-journal"))
        elif state == "live-handoff":
            marker = root / "live-binding"
            paused = dict(env, SCRIPTORIUM_STAGING_PAUSE="before-image",
                          SCRIPTORIUM_STAGING_PAUSE_FILE=str(marker))
            with subprocess.Popen([str(binary), "self", "update"], cwd=root, env=paused,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as child:
                helper_pid = arrive(marker, child)
                assert child.wait(timeout=10) == 3
        else:
            invoke([binary, "self", "update"], cwd=root, env=env, expected=3, lines=transcripts)
            settled = with_handoff(binary, ["--version"], root, env)
            assert settled.returncode == 0 and settled.stderr, settled
            assert not (binary.parent / ".scriptorium-update.json").exists()
            assert (binary.parent / ".scriptorium-update-result.json").exists()

        original = binary.read_bytes()
        request_count = len(api.requests) + len(assets.requests)

        def inventory():
            files = {}
            for file in binary.parent.iterdir():
                if not file.is_file() or file.is_symlink():
                    continue
                if file.name == ".scriptorium-update.lock":
                    # The live Windows helper holds a byte-range lock.
                    metadata = file.stat()
                    assert metadata.st_size == 0
                    files[file.name] = (metadata.st_dev, metadata.st_ino, metadata.st_mtime_ns)
                else:
                    files[file.name] = digest(file.read_bytes())
            return files

        try:
            for label, image in alternatives.items():
                replace_fixture_image(binary, image)
                before = inventory()
                for argv in (["--version"], ["self", "update"]):
                    refused = invoke([binary, *argv], cwd=root, env=env, expected=2, lines=transcripts)
                    assert "matching" in refused.stderr or "trusted build" in refused.stderr, (label, refused)
                    assert inventory() == before, (state, label, argv)
                    assert len(api.requests) + len(assets.requests) == request_count
        finally:
            replace_fixture_image(binary, original)
            if helper_pid is not None:
                wait_for_windows_helper_exit(helper_pid, terminate=True)
        matching = with_handoff(binary, ["self", "update"], root, env)
        expected = 0 if state == "saved-outcome" else 1
        assert matching.returncode == expected, (state, matching)
        assert len(api.requests) + len(assets.requests) == request_count


def windows_acl_cases(target, scratch, paths, basename, key, api, assets, evidence):
    import ctypes
    from ctypes import wintypes

    lines = Transcript(evidence / "windows-acl.jsonl")
    old_archive = paths[OLD] / basename
    for case in (
        "read-only-users", "inherited-users-modify", "everyone-create",
        "parent-delete-child", "different-owner", "null-dacl", "junction",
    ):
        root = scratch / f"acl-{case}"
        binary, env = install(target, paths, basename, assets, OLD, root)
        old = pair(binary)
        directory = binary.parent
        target_image = binary
        serve_release(api, assets, key, old_archive, target, OLD)
        before = len(api.requests)
        if case == "read-only-users":
            invoke(["icacls", directory, "/grant", "*S-1-5-32-545:(OI)(CI)RX"], cwd=root)
        elif case == "inherited-users-modify":
            invoke(["icacls", root, "/grant", "*S-1-5-32-545:(OI)(CI)M"], cwd=root)
        elif case == "everyone-create":
            invoke(["icacls", directory, "/grant", "*S-1-1-0:(WD)"], cwd=root)
        elif case == "parent-delete-child":
            invoke(["icacls", root, "/grant", "*S-1-1-0:(DC)"], cwd=root)
        elif case == "different-owner":
            invoke(["icacls", directory / RECEIPT, "/setowner", "*S-1-5-32-544"], cwd=root)
        elif case == "null-dacl":
            acl = ctypes.WinDLL("advapi32", use_last_error=True).SetNamedSecurityInfoW
            acl.argtypes = [wintypes.LPWSTR, wintypes.DWORD, wintypes.DWORD,
                            ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p]
            acl.restype = wintypes.DWORD
            result = acl(str(directory / RECEIPT), 1, 0x80000004, None, None, None, None)
            assert result == 0, result
        elif case == "junction":
            junction = root / "junction"
            invoke(["cmd.exe", "/c", "mklink", "/J", junction, directory], cwd=root)
            target_image = junction / binary.name
        expected = 0 if case == "read-only-users" else 2
        invoke([target_image, "self", "update"], cwd=root, env=env, expected=expected, lines=lines)
        assert (len(api.requests) > before) == (expected == 0), case
        assert pair(binary) == old, case


@contextmanager
def windows_file_without_delete_share(file, *, share_reads=False):
    import ctypes
    from ctypes import wintypes

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.CreateFileW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD,
                                  ctypes.c_void_p, wintypes.DWORD, wintypes.DWORD,
                                  wintypes.HANDLE]
    kernel.CreateFileW.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    kernel.CloseHandle.restype = wintypes.BOOL
    handle = kernel.CreateFileW(str(file), 0x80000000, int(share_reads), None, 3, 0x80, None)
    assert handle != ctypes.c_void_p(-1).value and handle is not None, ctypes.get_last_error()
    try:
        yield
    finally:
        assert kernel.CloseHandle(handle)


def windows_handoff_cases(target, scratch, paths, basename, key, api, assets, evidence):
    lines = Transcript(evidence / "windows-handoff.jsonl")
    archive = paths[NEW] / basename
    root = scratch / "helper-start-failure"
    binary, env = install(target, paths, basename, assets, OLD, root)
    original = pair(binary)
    occupied = binary.parent / ".scriptorium-update-helper.exe"
    occupied.write_bytes(b"occupied fixture")
    invoke(["icacls", occupied, "/setowner", f"*{windows_user_sid(root)}"], cwd=root)
    with windows_file_without_delete_share(occupied):
        serve_release(api, assets, key, archive, target, NEW)
        invoke([binary, "self", "update"], cwd=root, env=env, expected=1, lines=lines)
        assert pair(binary) == original
    request_count = len(api.requests)
    invoke([binary, "self", "update"], cwd=root, env=env, expected=1, lines=lines)
    assert len(api.requests) == request_count and pair(binary) == original
    for rollback in (False, True):
        for ordinary_first in (False, True):
            root = scratch / f"ordering-{rollback}-{ordinary_first}"
            binary, env = install(target, paths, basename, assets, OLD, root)
            original = pair(binary)
            serve_release(api, assets, key, archive, target, NEW)
            if rollback:
                lines.append(kill_at(binary, ["self", "update"], root, env, "after-image"))
            else:
                marker = root / "live-helper"
                paused = dict(env, SCRIPTORIUM_STAGING_PAUSE="before-image",
                              SCRIPTORIUM_STAGING_PAUSE_FILE=str(marker))
                with subprocess.Popen([str(binary), "self", "update"], cwd=root, env=paused,
                                      stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as child:
                    helper_pid = arrive(marker, child)
                    assert child.wait(timeout=10) == 3
                    before = len(api.requests)
                    invoke([binary, "--version"], cwd=root, env=env, expected=3, lines=lines)
                    assert int(marker.read_text()) == helper_pid and len(api.requests) == before
                    wait_for_windows_helper_exit(helper_pid, terminate=True)
                # The earlier helper died before image replacement. This
                # fixture starts a new successful update in a fresh root.
                settles = with_handoff(binary, ["self", "update"], root, env)
                assert settles.returncode == 1, settles
                assert len(api.requests) == before
                invoke([binary, "self", "update"], cwd=root, env=env, expected=3, lines=lines)
            request_count = len(api.requests)
            effects = root / "effects.md"
            effects.write_text(
                "# Effects\n\n```{python}\n"
                "from pathlib import Path\nPath('ran.txt').write_text('ran')\n```\n",
                encoding="utf-8",
            )
            if rollback:
                previous = binary.with_name(".scriptorium-update-helper.exe")
                with windows_file_without_delete_share(previous, share_reads=True):
                    invoke([binary, "render", effects], cwd=root, env=env, expected=3, lines=lines)
                    assert binary.with_name(".scriptorium-update-recovery.exe").is_file()
                assert not (root / "ran.txt").exists()
            if ordinary_first:
                first = with_handoff(binary, ["--version"], root, env)
                second = with_handoff(binary, ["--version"], root, env)
                assert first.returncode == second.returncode == 0
                assert ("update" in first.stderr.lower()) and not second.stderr
                lines.append({"ordinaryFirst": first.stderr, "ordinarySecond": second.stderr})
            update = with_handoff(binary, ["self", "update"], root, env)
            assert update.returncode == int(rollback), update
            after = invoke([binary, "--version"], cwd=root, env=env, lines=lines)
            assert not after.stderr
            assert len(api.requests) == request_count
            if rollback:
                assert pair(binary) == original
                assert not (root / "ran.txt").exists(), "The Windows helper replayed a document command."
                invoke([binary, "render", effects], cwd=root, env=env, lines=lines)
                assert (root / "ran.txt").read_text() == "ran"
            else:
                assert after.stdout.strip() == f"scriptorium {NEW}"
            # Only this subsequent explicit invocation may check the service again.
            serve_release(api, assets, key, archive, target, NEW,
                          signature=not rollback)
            invoke([binary, "self", "update"], cwd=root, env=env, expected=int(rollback), lines=lines)
            assert len(api.requests) > request_count


def brew_case(paths, basename, assets, scratch, evidence):
    host_brew = shutil.which("brew")
    assert host_brew is not None, "Homebrew is required on the macOS ARM runner"
    source = invoke([host_brew, "--repository"], cwd=scratch).stdout.strip()
    prefix = scratch / "isolated-homebrew"
    invoke(["git", "clone", "--local", "--no-hardlinks", source, prefix], cwd=scratch)
    brew = prefix / "bin/brew"
    home = scratch / "brew-home"
    home.mkdir()
    env = dict(os.environ, HOME=str(home), HOMEBREW_CACHE=str(home / "cache"),
               HOMEBREW_LOGS=str(home / "logs"), HOMEBREW_TEMP=str(home / "tmp"),
               HOMEBREW_NO_ANALYTICS="1", HOMEBREW_NO_AUTO_UPDATE="1",
               HOMEBREW_NO_INSTALL_FROM_API="1", HOMEBREW_NO_INSTALL_CLEANUP="1",
               HOMEBREW_NO_AUTOREMOVE="1",
               PATH=f"{prefix / 'bin'}{os.pathsep}{os.environ['PATH']}")
    for variable in ("HOMEBREW_PREFIX", "HOMEBREW_CELLAR", "HOMEBREW_REPOSITORY"):
        env.pop(variable, None)
    lines = Transcript(evidence / "homebrew.jsonl")
    invoke([brew, "tap-new", "--no-git", "draft/staging"], cwd=scratch, env=env, lines=lines)
    tap = Path(invoke([brew, "--repository", "draft/staging"], cwd=scratch, env=env).stdout.strip())
    assert tap.is_relative_to(prefix), tap
    formula = paths[NEW] / "scriptorium.rb"
    source_text = formula.read_text(encoding="utf-8")
    archive = (paths[NEW] / basename).read_bytes()
    assert f"http://127.0.0.1:{assets.port}/install/{NEW}/{basename}" in source_text
    assert digest(archive) in source_text, "The generated formula needs the dist archive checksum."
    (tap / "Formula").mkdir(exist_ok=True)
    shutil.copyfile(formula, tap / "Formula/scriptorium.rb")
    assets.serve(f"/install/{NEW}/{basename}", archive)
    invoke([brew, "install", "draft/staging/scriptorium"], cwd=scratch, env=env, lines=lines)
    binary = prefix / "bin/scriptorium"
    assert invoke([binary, "--version"], cwd=scratch, env=env, lines=lines).stdout.strip() == f"scriptorium {NEW}"
    refusal = invoke([binary, "self", "update"], cwd=scratch, env=env, expected=2, lines=lines)
    assert "Homebrew owns this executable" in refusal.stderr
    # Force removes the keg in this private prefix without asking Homebrew
    # to enumerate every formula while looking for unused config files.
    assert binary.resolve().is_relative_to(prefix / "Cellar/scriptorium")
    invoke([brew, "uninstall", "--force", "--formula", "--ignore-dependencies", "scriptorium"],
           cwd=scratch, env=env, lines=lines)
    assert not binary.exists()
    (evidence / "homebrew.json").write_text(json.dumps(lines, indent=2), encoding="utf-8")


def wait_for_windows_helper_exit(pid, *, terminate=False):
    import ctypes
    from ctypes import wintypes

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
    kernel.WaitForSingleObject.restype = wintypes.DWORD
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    kernel.CloseHandle.restype = wintypes.BOOL
    handle = kernel.OpenProcess(0x00100000, False, pid)  # SYNCHRONIZE
    if not handle:
        assert ctypes.get_last_error() == 87  # The PID no longer identifies a process.
        assert not terminate, "The helper exited before it could be terminated."
        return
    try:
        if terminate:
            os.kill(pid, signal.SIGTERM)
        assert kernel.WaitForSingleObject(handle, 30000) == 0
    finally:
        assert kernel.CloseHandle(handle)


def crash_cases(target, scratch, paths, basename, key, api, assets, evidence):
    windows = target.endswith("-msvc")
    archive = paths[NEW] / basename
    new_digest = digest(archive_member(archive, target)[1])
    def sides(*transitions):
        return [f"{side}-{transition}" for transition in transitions for side in ("before", "after")]

    # The phase names describe what the fixture must do before the crash.
    cases = [
        (checkpoint, "activate", False)
        for checkpoint in sides("copy-old-image", "copy-old-receipt", "copy-staged-image",
                                "journal", "image", "receipt") + ["before-commit"]
    ]
    cases.append(("after-commit", "activate", True))
    if windows:
        cases.extend((checkpoint, "activate", False) for checkpoint in
                     sides("copy-helper") + ["before-helper"])
        cases.extend((checkpoint, "activate", True) for checkpoint in
                     ["after-helper-ready", *sides("outcome")])
    cases.extend((checkpoint, "rollback", False) for checkpoint in
                 sides("rollback-image", "rollback-receipt"))
    if windows:
        cases.extend((checkpoint, "rollback", False) for checkpoint in
                     sides("copy-recovery-helper", "outcome"))

    cleanup = ["remove-old-image", "remove-old-receipt", "remove-staged-image"]
    if windows:
        cleanup.extend(["remove-helper", "remove-handoff"])
    cleanup.append("remove-journal")
    cases.extend((checkpoint, "committed-cleanup", True) for checkpoint in sides(*cleanup))
    if windows:
        cleanup.insert(cleanup.index("remove-handoff"), "remove-recovery-helper")
    cases.extend((checkpoint, "rollback-cleanup", False) for checkpoint in sides(*cleanup))

    transaction_files = {
        "old-image": ".scriptorium-update-old",
        "old-receipt": ".scriptorium-update-old.json",
        "staged-image": ".scriptorium-update-new.exe" if windows else ".scriptorium-update-new",
        "helper": ".scriptorium-update-helper.exe",
        "recovery-helper": ".scriptorium-update-recovery.exe",
        "handoff": ".scriptorium-update-handoff.json",
        "journal": ".scriptorium-update.json",
    }
    journal = transaction_files["journal"]
    records = Transcript(evidence / "crash-receipts.jsonl")
    for checkpoint, phase, committed in cases:
        binary, env = install(target, paths, basename, assets, OLD, scratch / f"{phase}-{checkpoint}")
        root = binary.parent.parent
        original = pair(binary)
        expected_receipt = json.loads(original[1])
        if committed:
            expected_receipt.update(version=NEW, sha256=new_digest)
        serve_release(api, assets, key, archive, target, NEW)

        if phase in ("rollback", "rollback-cleanup"):
            setup = kill_at(binary, ["self", "update"], root, env, "after-receipt")
            records.append(dict(setup, phase=phase, prepares=checkpoint))
        effects = root / "effects.md"
        effects.write_text(
            "# Interrupted command\n\n```{python}\n"
            "from pathlib import Path\nPath('ran.txt').write_text('ran')\n```\n",
            encoding="utf-8",
        )
        interrupted_command = ["render", effects]
        local_only = (len(api.requests), len(assets.requests))
        if windows and phase == "committed-cleanup":
            # The next launch cleans after the activation helper has saved
            # the committed outcome and released its executable.
            invoke([binary, "self", "update"], cwd=root, env=env, expected=3)
            handoff = binary.with_name(".scriptorium-update-handoff.json")
            wait_for_windows_helper_exit(json.loads(handoff.read_bytes())["helper_pid"])
            assert binary.with_name(".scriptorium-update-result.json").is_file(), checkpoint
            local_only = (len(api.requests), len(assets.requests))
            event = kill_at(binary, interrupted_command, root, env, checkpoint)
        elif windows and phase == "rollback-cleanup":
            # Stop the recovery helper with the restored pair and journal
            # still present. The next launch persists the rollback outcome
            # and enters cleanup without a live helper.
            setup = kill_at(binary, ["--version"], root, env, "after-rollback-receipt")
            records.append(dict(setup, phase=phase, prepares=checkpoint))
            assert setup["helperWasTerminated"] and setup["initiatingStatus"] == 3, checkpoint
            assert pair(binary) == original, checkpoint
            assert not binary.with_name(".scriptorium-update-result.json").exists(), checkpoint
            event = kill_at(binary, interrupted_command, root, env, checkpoint)
        elif phase in ("rollback", "rollback-cleanup"):
            event = kill_at(binary, interrupted_command, root, env, checkpoint)
        else:
            event = kill_at(binary, ["self", "update"], root, env, checkpoint)
            local_only = (len(api.requests), len(assets.requests))

        surviving = sorted(path.name for path in binary.parent.iterdir())
        if checkpoint.startswith(("before-copy-", "after-copy-", "before-remove-", "after-remove-")):
            side, operation, name = checkpoint.split("-", 2)
            assert (transaction_files[name] in surviving) == (
                side == ("after" if operation == "copy" else "before")
            ), checkpoint
        if checkpoint.startswith(("before-remove-", "after-remove-")):
            assert (journal in surviving) == (checkpoint != "after-remove-journal"), checkpoint
            if name == "journal":
                assert not (set(transaction_files.values()) - {journal}) & set(surviving), checkpoint
        # On Unix a process that started from the new image before rollback
        # must exit 1 instead of running the caller's command from that image.
        first_status = int(not windows and not committed and pair(binary)[0] != original[0])
        observations = []
        for attempt, status in enumerate((first_status, 0), 1):
            statuses = []
            settled = with_handoff(binary, ["--version"], root, env, statuses=statuses)
            assert settled.returncode == status, (checkpoint, phase, attempt, settled)
            if attempt == 2:
                assert statuses == [0], (checkpoint, phase, statuses)
            assert settled.stdout.strip() == ("" if status else f"scriptorium {NEW if committed else OLD}")
            actual = pair(binary)
            if committed:
                assert actual[0] == new_digest and json.loads(actual[1]) == expected_receipt, checkpoint
            else:
                assert actual == original, checkpoint
            assert (len(api.requests), len(assets.requests)) == local_only, checkpoint
            assert not binary.with_name(journal).exists()
            assert not (root / "ran.txt").exists(), (checkpoint, phase, attempt)
            observations.append(dict(status=settled.returncode, attempts=statuses, stdout=settled.stdout,
                                     stderr=settled.stderr, executableSha256=actual[0],
                                     receiptSha256=digest(actual[1])))
        assert observations[1]["stderr"] == "", (checkpoint, phase, observations)
        records.append(dict(event, committed=committed, phase=phase, surviving=surviving,
                            apiRequests=0, assetRequests=0, observations=observations,
                            executableSha256=actual[0], receiptSha256=digest(actual[1]),
                            recoveryStatus=observations[0]["status"], repeatedStatus=observations[1]["status"]))
        shutil.rmtree(root)
    (evidence / "crash-receipts.json").write_text(json.dumps(records, indent=2), encoding="utf-8")


def main():
    dist = Path(sys.argv[1]).resolve()
    target = sys.argv[2]
    evidence = Path(sys.argv[3]).resolve()
    evidence.mkdir(parents=True, exist_ok=True)
    native_floor(target)
    repo = Path.cwd()
    key = Ed25519PrivateKey.generate()
    with (tempfile.TemporaryDirectory(prefix="scriptorium-stage-") as work,
          Service(evidence / "api-requests.jsonl") as api,
          Service(evidence / "asset-requests.jsonl") as assets):
        scratch = Path(work).resolve()
        os.chmod(scratch, 0o700)
        paths, basename = build(dist, repo, target, evidence, key, api, assets)
        groups = [run_cases, crash_cases, binding_cases]
        if target.endswith("-msvc"):
            groups.extend([windows_handoff_cases, windows_acl_cases])
        def record(group, *args):
            try:
                group(*args)
            except Exception:
                import traceback
                result = {"group": group.__name__, "status": 1, "traceback": traceback.format_exc()}
                failures.append(group.__name__)
                print(result["traceback"], file=sys.stderr)
            else:
                result = {"group": group.__name__, "status": 0}
            results.append(result)

        failures = []
        results = Transcript(evidence / "group-results.jsonl")
        for group in groups:
            record(group, target, scratch, paths, basename, key, api, assets, evidence)
        if target.endswith("-darwin"):
            # Homebrew's install sandbox allows writes in Darwin's default
            # temporary directory and rejects a brew executable located there.
            with tempfile.TemporaryDirectory(prefix="scriptorium-brew-", dir=evidence.parent) as brew_root:
                record(brew_case, paths, basename, assets, Path(brew_root).resolve(), evidence)
        if failures:
            raise RuntimeError(f"Staged acceptance failed: {', '.join(failures)}")



if __name__ == "__main__":
    main()
