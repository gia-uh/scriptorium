"""These fixtures never use a release key or contact a release server."""

from hashlib import sha256
import io
import json
import sys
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


@pytest.fixture
def isolated_profile(tmp_path, monkeypatch):
    namespace = profile["check"].__globals__
    monkeypatch.setitem(namespace, "ROOT", tmp_path)
    monkeypatch.setitem(namespace, "STABLE", True)
    (tmp_path / "tools").mkdir()
    return tmp_path / "tools/release-public.hex"


def probe(arg):
    stdout = "scriptorium " + profile["VERSION"] if arg == "--version" else "[]"
    return subprocess.CompletedProcess([arg], 0, stdout, "")


@pytest.mark.parametrize("stable", [False, True])
def test_wrong_profile(isolated_profile, monkeypatch, stable):
    monkeypatch.setitem(profile["check"].__globals__, "STABLE", stable)
    isolated_profile.write_text("42" * 32)
    with pytest.raises(AssertionError):
        profile["check"](probe, "x86_64-unknown-linux-gnu")


def test_stable_requires_public_key(isolated_profile):
    with pytest.raises(FileNotFoundError):
        profile["check"](probe, "x86_64-unknown-linux-gnu")
    isolated_profile.write_text("42" * 31)
    with pytest.raises(ValueError, match="32 bytes"):
        profile["check"](probe, "x86_64-unknown-linux-gnu")


def archives(tmp_path):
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
    return payload


def test_manifest(tmp_path):
    payload = archives(tmp_path)

    def prepare():
        return release["manifest"](tmp_path, "1.0.0", "2099-01-01T00:00:00Z")

    raw = prepare()
    assert raw.count(sha256(payload).hexdigest().encode()) == 3
    path = next(tmp_path.glob("*.zip"))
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


def test_published_requires_drills(tmp_path):
    result = subprocess.run([sys.executable, ROOT / "tools/qualify.py", "published",
                             "--tag", "v1.0.0", "--output", tmp_path / "output"],
                            capture_output=True, text=True)
    assert result.returncode == 2 and "--drills" in result.stderr


def test_published_drills(tmp_path, monkeypatch):
    ed = pytest.importorskip("cryptography.hazmat.primitives.asymmetric.ed25519")
    from cryptography.exceptions import InvalidSignature

    def digest(data):
        return sha256(data).hexdigest()

    signer, witness = ed.Ed25519PrivateKey.generate(), ed.Ed25519PrivateKey.generate()
    tools = tmp_path / "tools"
    tools.mkdir()
    public = signer.public_key().public_bytes_raw()
    (tools / "release-public.hex").write_text(public.hex())
    (tools / "drill-public.hex").write_text(witness.public_key().public_bytes_raw().hex())
    drills = tmp_path / "evidence"
    drills.mkdir()
    path = drills / "drills.json"
    sig = drills / "drills.json.sig"
    archives(tmp_path)
    raw = release["manifest"](tmp_path, "1.0.0", "2099-01-01T00:00:00Z")
    metadata = tmp_path / release["NAME"]
    metadata.write_bytes(raw)
    metadata.with_suffix(".json.sig").write_bytes(signer.sign(raw))
    revision = "a" * 40
    report = dict(schema="scriptorium-drills-v1", revision=revision, tag="v1.0.0",
                  public_sha256=digest(public), manifest_sha256=digest(raw),
                  signature_sha256=digest(signer.sign(raw)), hosts={})
    old, receipt = digest(b"earlier"), digest(b"receipt")
    for asset in json.loads(raw)["targets"]:
        target = asset["triple"]
        script = tmp_path / release["installer"](target)
        script.write_bytes(script.name.encode())

        def row(status=0, sha=asset["exe_sha256"], **extra):
            return dict(command="fixture", output="observed", status=status, sha256=sha, **extra)

        cases = dict(clean_install=row(), output_replay=row(), verified_reinstall=row(),
                     previous_production=row(0, old, public_sha256=digest(public)),
                     native_fetch=row(0, asset["sha256"], manifest_sha256=digest(raw),
                                      signature_sha256=report["signature_sha256"]),
                     upgrade=row(), interrupted_recovery=row(),
                     invalid_signature=row(1, old, receipt_sha256=receipt))
        if target.endswith("msvc"):
            cases.update(upgrade=row(3, old), pending_completion=row())
        report["hosts"][target] = dict(system=target, installer_sha256=digest(script.read_bytes()),
                                       previous=dict(version="0.9.0", exe_sha256=old,
                                                     receipt_sha256=receipt), cases=cases)

    published = release["published"]
    monkeypatch.setitem(published.__globals__, "ROOT", tmp_path)
    monkeypatch.setitem(published.__globals__, "VERSION", "1.0.0")
    monkeypatch.setattr(subprocess, "check_output", lambda *a, **kw: revision)
    calls = []
    monkeypatch.setattr(subprocess, "run", lambda args, **kw: calls.append(args))

    def check():
        path.write_text(json.dumps(report))
        sig.write_bytes(witness.sign(path.read_bytes()))
        published("v1.0.0", tmp_path, drills)

    with pytest.raises(FileNotFoundError):
        published("v1.0.0", tmp_path, drills)
    check()
    assert "scriptorium-cli-installer.ps1" in calls[-2]
    assert "scriptorium-cli-installer.sh" in calls[-2]
    assert calls[-1][1].name == "dist-archive.py"
    assert (tmp_path / "drills.json").read_bytes() == path.read_bytes()
    sig.write_bytes(signer.sign(path.read_bytes()))
    with pytest.raises(InvalidSignature):
        published("v1.0.0", tmp_path, drills)
    for host in report["hosts"].values():
        for case in list(host["cases"]):
            removed = host["cases"].pop(case)
            with pytest.raises(ValueError, match=case):
                check()
            host["cases"][case] = removed
    for obj, field, bad in [
        (report, "revision", "b" * 40),
        (host, "installer_sha256", old),
        (host["previous"], "version", "1.0.0"),
        (cases["native_fetch"], "manifest_sha256", old),
        (cases["invalid_signature"], "receipt_sha256", old),
        (cases["interrupted_recovery"], "sha256", old),
        (cases["upgrade"], "status", 1),
        (cases["clean_install"], "output", ""),
    ]:
        original = obj[field]
        obj[field] = bad
        with pytest.raises(ValueError):
            check()
        obj[field] = original
