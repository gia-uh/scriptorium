"""The inventory binds each installer and executable to its archive."""

import hashlib
import io
from pathlib import Path
import runpy
import tarfile
import zipfile

import pytest

release = runpy.run_path(str(Path(__file__).parents[1] / "tools/native_release.py"))


def test_manual_manifest(tmp_path):
    lines = []
    for target in release["TARGETS"]:
        archive = tmp_path / release["archive_name"](target)
        data = target.encode()
        if archive.suffix == ".zip":
            with zipfile.ZipFile(archive, "w") as out:
                out.writestr("scriptorium.exe", data)
        else:
            with tarfile.open(archive, "w:gz") as out:
                member = tarfile.TarInfo("package/scriptorium")
                member.size = len(data)
                out.addfile(member, io.BytesIO(data))
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        archive.with_name(archive.name + ".sha256").write_text(digest)
        lines.append(f"v{release['VERSION']} {archive.name} {digest}")
    for installer in release["INSTALLERS"]:
        (tmp_path / installer).write_text("\n".join(lines))
    manifest = release["manifest"]
    report = manifest(tmp_path, "a" * 40)
    assert len(report["archives"]) == 3
    assert report != manifest(tmp_path, "b" * 40)
    for target, row in report["archives"].items():
        assert row["executable_sha256"] == hashlib.sha256(target.encode()).hexdigest()
    (tmp_path / installer).write_text("missing")
    with pytest.raises(ValueError, match="installer"):
        manifest(tmp_path, "a" * 40)
    archive.write_bytes(b"corrupt")
    with pytest.raises(ValueError, match="checksum"):
        manifest(tmp_path, "a" * 40)
