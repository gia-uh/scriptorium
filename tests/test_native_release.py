"""These fixtures never use a release key or contact a release server."""

from hashlib import sha256
import io
from pathlib import Path
import runpy
import subprocess
import tarfile
import zipfile

import pytest

ROOT = Path(__file__).resolve().parents[1]
release = runpy.run_path(str(ROOT / "tools/native_release.py"))
profile = runpy.run_path(str(ROOT / "crates/scriptorium/tests/dist_profile.py"))


def test_staging_versions():
    change = profile["staging_version"]
    for name in ("Cargo.toml", "crates/scriptorium/Cargo.toml", "Cargo.lock"):
        path = ROOT / name
        raw = path.read_bytes()
        revised = change(path, raw, "1.0.1")
        assert b'1.0.1"' in revised
        with pytest.raises(ValueError):
            change(path, b"", "1.0.1")


def test_wrong_profile():
    def call(arg):
        stdout = "scriptorium " + profile["VERSION"] if arg == "--version" else "[]"
        return subprocess.CompletedProcess([arg], 0, stdout, "")

    with pytest.raises(AssertionError):
        profile["check"](call, "x86_64-unknown-linux-gnu")


def test_manifest(tmp_path):
    payload = b"fixture"
    for target in release["FLOORS"]:
        path = tmp_path / release["archive_name"](target)
        if path.suffix == ".zip":
            with zipfile.ZipFile(path, "w") as archive:
                archive.writestr("scriptorium.exe", payload)
        else:
            with tarfile.open(path, "w:gz") as archive:
                member = tarfile.TarInfo("package/scriptorium")
                member.size = len(payload)
                archive.addfile(member, io.BytesIO(payload))
        path.with_name(path.name + ".sha256").write_text(sha256(path.read_bytes()).hexdigest())

    def prepare():
        return release["manifest"](tmp_path, "1.0.0", "2099-01-01T00:00:00Z")

    raw = prepare()
    assert raw.count(sha256(payload).hexdigest().encode()) == 3
    path.write_bytes(b"bad")
    with pytest.raises(ValueError, match="checksum"):
        prepare()


def test_signature(tmp_path):
    # The archive job installs cryptography for the staging tests.
    ed = pytest.importorskip("cryptography.hazmat.primitives.asymmetric.ed25519")
    from cryptography.exceptions import InvalidSignature

    key = ed.Ed25519PrivateKey.generate()
    path = tmp_path / release["NAME"]
    path.write_bytes(b"{}")
    path.with_name(path.name + ".sig").write_bytes(key.sign(b"changed"))
    with pytest.raises(InvalidSignature):
        release["verify"](tmp_path, "1.0.0", key.public_key().public_bytes_raw())
