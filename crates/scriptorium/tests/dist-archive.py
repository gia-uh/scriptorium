"""Exercise a real dist archive outside the checkout with no build tools on PATH."""

import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import zipfile


def check(directory: Path, target: str) -> None:
    windows = target.endswith("-msvc")
    suffix = "zip" if windows else "tar.gz"
    archive = directory / f"scriptorium-cli-{target}.{suffix}"
    checksum = archive.with_name(f"{archive.name}.sha256").read_text().split()[0]
    with archive.open("rb") as stream:
        assert hashlib.file_digest(stream, "sha256").hexdigest() == checksum

    with tempfile.TemporaryDirectory(prefix="scriptorium-dist-") as scratch:
        root = Path(scratch).resolve()
        unpacked = root / "archive"
        unpacked.mkdir()
        if windows:
            with zipfile.ZipFile(archive) as source:
                source.extractall(unpacked)
        else:
            with tarfile.open(archive, "r:gz") as source:
                source.extractall(unpacked, filter="data")
        name = "scriptorium.exe" if windows else "scriptorium"
        (binary,) = unpacked.rglob(name)
        tool_path = root / "empty-path"
        tool_path.mkdir()
        home = root / "home"
        home.mkdir()
        env = {
            "PATH": str(tool_path),
            "HOME": str(home),
            "USERPROFILE": str(home),
            "TMP": str(root),
            "TEMP": str(root),
            "TMPDIR": str(root),
        }
        if windows:
            env["SystemRoot"] = os.environ["SystemRoot"]

        def run(*args: str) -> str:
            return subprocess.check_output(
                [str(binary), *args], cwd=root, env=env, text=True, timeout=120
            )

        assert run("--version").strip() == "scriptorium 1.0.0-rc.1"
        refusal = subprocess.run(
            [str(binary), "self", "update"], cwd=root, env=env, text=True,
            capture_output=True, timeout=30,
        )
        assert refusal.returncode == 2, refusal
        assert "no release public key" in refusal.stderr, refusal
        assert not (binary.parent / "scriptorium.install.json").exists()
        (root / "sample.md").write_text(
            "# Archive smoke\n\nAn equation $x^2 + y^2 = z^2$.\n\n"
            "```python export=hello.py\nprint('hello')\n```\n",
            encoding="utf-8",
        )
        run("render", "sample.md", "--no-execute")
        assert (root / "sample.pdf").read_bytes().startswith(b"%PDF-")
        run("tangle", "sample.md")
        assert (root / "hello.py").read_text(encoding="utf-8") == "print('hello')\n"
        run("render", "sample.md", "--format", "docs", "--no-execute")
        assert (root / "sample" / "search.json").stat().st_size
        with binary.open("rb") as stream:
            print(f"{target} executable SHA256 {hashlib.file_digest(stream, 'sha256').hexdigest()}")


if __name__ == "__main__":
    check(Path(sys.argv[1]), sys.argv[2])
