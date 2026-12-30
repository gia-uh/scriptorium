"""The workspace version selects the expected archive and Cargo profile."""

import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[3]
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
STABLE = bool(re.fullmatch(r"\d+\.\d+\.\d+", VERSION))


def public_digest():
    key = bytes.fromhex((ROOT / "tools/release-public.hex").read_text().strip())
    if len(key) != 32:
        raise ValueError("The approved Ed25519 public key must have 32 bytes.")
    return hashlib.sha256(key).hexdigest()


def check(call, target):
    version = call("--version")
    assert version.returncode == 0 and version.stdout.strip() == f"scriptorium {VERSION}", version
    probe = call("--internal-update-probe")
    if STABLE:
        assert probe.returncode == 0, probe
        assert json.loads(probe.stdout) == [
            VERSION, target, "gia-uh/scriptorium", "production", "https://api.github.com/",
            "https://release-assets.githubusercontent.com/", public_digest(),
        ], probe
    else:
        assert probe.returncode == 2 and "no release public key" in probe.stderr, probe


def staging_version(file, original, version):
    """Only workspace packages and their exact path constraints change."""
    escaped = re.escape(VERSION.encode())
    if file.name == "Cargo.lock":
        prefix = rb'(name = "scriptorium-(?:cli|core|pdf)"\r?\nversion = ")'
        count = 3
    elif file.parent.name == "scriptorium" and file.parent.parent.name == "crates":
        prefix = rb'(scriptorium-(?:core|pdf) = \{ path = "[^"]+", version = "=)'
        count = 2
    else:
        prefix = rb'(^version = ")'
        count = 1
    data, matches = re.subn(prefix + escaped + b'"', lambda m: m[1] + version.encode() + b'"',
                            original, flags=re.MULTILINE)
    if matches != count:
        raise ValueError(f"{file} has {matches} version fields, expected {count}.")
    return data


if __name__ == "__main__":
    check(lambda *args: subprocess.run([sys.argv[1], *args], text=True,
                                       capture_output=True, timeout=30), "x86_64-unknown-linux-gnu")
    print(VERSION, "stable" if STABLE else "candidate")
