"""Exercise a real dist archive outside the checkout with no build tools on PATH."""

import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import zipfile
import uuid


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

        prefix = []
        if sys.platform == "darwin":
            prefix = [
                "/usr/bin/sandbox-exec", "-p",
                '(version 1)(allow default)(deny network*)'
                '(deny file-read* (subpath "/opt/homebrew") (subpath "/Applications")'
                ' (subpath "/Library/Developer"))',
            ]
        rule = f"Scriptorium offline test {uuid.uuid4()}"
        if windows:
            subprocess.run(
                ["pwsh", "-NoProfile", "-Command",
                 "$ErrorActionPreference = 'Stop'; "
                 "New-NetFirewallRule -DisplayName $env:SCRIPTORIUM_TEST_RULE "
                 "-Program $env:SCRIPTORIUM_TEST_BINARY -Direction Outbound -Action Block | Out-Null"],
                env=dict(os.environ, SCRIPTORIUM_TEST_RULE=rule, SCRIPTORIUM_TEST_BINARY=str(binary)),
                check=True, timeout=30,
            )
        try:
            def call(*args: str):
                return subprocess.run(
                    [*prefix, str(binary), *args], cwd=root, env=env, text=True,
                    capture_output=True, timeout=120,
                )

            def run(*args: str) -> str:
                output = call(*args)
                assert output.returncode == 0, (args, output.stdout, output.stderr)
                return output.stdout

            assert run("--version").strip() == "scriptorium 1.0.0-rc.1"
            refusal = call("self", "update")
            assert refusal.returncode == 2, refusal
            assert "no release public key" in refusal.stderr, refusal
            assert not (binary.parent / "scriptorium.install.json").exists()
            pending = binary.parent / ".scriptorium-update.json"
            pending.write_text("{}", encoding="utf-8")
            pending_before = pending.read_bytes()
            for verb in (("--version",), ("self", "update")):
                refused_state = call(*verb)
                assert refused_state.returncode == 2, refused_state
                assert "matching trusted build" in refused_state.stderr
                assert pending.read_bytes() == pending_before
                assert not pending.with_name(".scriptorium-update.lock").exists()
            pending.unlink()

            (root / "sample.md").write_text(
                "# Archive smoke\n\nAn equation $x^2 + y^2 = z^2$.\n\n"
                "```python {export=hello.py}\nprint('hello')\n```\n",
                encoding="utf-8",
            )
            run("render", "sample.md", "--no-execute")
            assert (root / "sample.pdf").read_bytes().startswith(b"%PDF-")
            run("tangle", "sample.md")
            assert (root / "hello.py").read_text(encoding="utf-8") == "print('hello')\n"
            run("render", "sample.md", "--format", "docs", "--no-execute")
            assert (root / "sample" / "search.json").stat().st_size
            (root / "slides.md").write_text(
                "---\ntheme: deck\n---\n\n# First\n\nSlide text.\n\n# Second\n\nSlide math $a+b$.\n",
                encoding="utf-8",
            )
            run("render", "slides.md", "--no-execute")
            assert (root / "slides.pdf").read_bytes().startswith(b"%PDF-")
            (root / "execution.md").write_text(
                "# Missing runtime\n\n```{python}\nprint('hello')\n```\n", encoding="utf-8"
            )
            unavailable = call("render", "execution.md")
            assert unavailable.returncode != 0, unavailable
            assert "interpreter" in unavailable.stderr and "python" in unavailable.stderr, unavailable
            assert "execution.md" in unavailable.stderr, unavailable
            run("render", "execution.md", "--no-execute")
            with binary.open("rb") as stream:
                print(f"{target} executable SHA256 {hashlib.file_digest(stream, 'sha256').hexdigest()}")
        finally:
            if windows:
                subprocess.run(
                    ["pwsh", "-NoProfile", "-Command",
                     "$ErrorActionPreference = 'Stop'; "
                     "Remove-NetFirewallRule -DisplayName $env:SCRIPTORIUM_TEST_RULE"],
                    env=dict(os.environ, SCRIPTORIUM_TEST_RULE=rule), check=True, timeout=30,
                )


if __name__ == "__main__":
    check(Path(sys.argv[1]), sys.argv[2])
