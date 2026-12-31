"""All 1.0 installations require an explicit manual upgrade."""

import hashlib
from pathlib import Path
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[3]
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]


def check(call, binary):
    result = call("--version")
    assert result.returncode == 0 and result.stdout.strip() == f"scriptorium {VERSION}", result

    def snapshot():
        return {p.name: (p.stat().st_mtime_ns, hashlib.sha256(p.read_bytes()).digest())
                for p in binary.parent.iterdir() if p.is_file()}

    before = snapshot()
    for extra in ([], ["--force"], ["--help"]):
        refused = call("self", "update", *extra)
        assert refused.returncode == 2 and not refused.stdout, refused
        assert "manual upgrade" in refused.stderr and "SHA-256" in refused.stderr, refused
        assert snapshot() == before, "The refusal changed the installation."


if __name__ == "__main__":
    check(lambda *args: subprocess.run([sys.argv[1], *args], text=True,
                                       capture_output=True, timeout=30), Path(sys.argv[1]))
    print(VERSION, "manual")
