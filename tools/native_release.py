"""The publisher prepares unsigned metadata and checks the externally signed bytes."""

import argparse
from datetime import datetime, timezone
from hashlib import sha256
import json
from pathlib import Path
import platform
import re
import subprocess
import tarfile
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[1]
NAME = "scriptorium-update-v1.json"
REPO = "gia-uh/scriptorium"
FLOORS = {
    "x86_64-unknown-linux-gnu": "6.8.0",
    "aarch64-apple-darwin": "15.8.3",
    "x86_64-pc-windows-msvc": "10.0.20348",
}
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]


def archive_name(target):
    ext = "zip" if target.endswith("msvc") else "tar.gz"
    return f"scriptorium-cli-{target}.{ext}"


def image(path):
    if path.suffix == ".zip":
        with zipfile.ZipFile(path) as archive:
            member, = [n for n in archive.namelist() if n.split("/")[-1] == "scriptorium.exe"]
            data = archive.read(member)
    else:
        with tarfile.open(path, "r:gz") as archive:
            entry, = [m for m in archive if m.isfile() and m.name.split("/")[-1] == "scriptorium"]
            member = entry.name
            data = archive.extractfile(entry).read()
    if not data or any(not re.fullmatch(r"[a-zA-Z0-9._+-]+", part) or part in {".", ".."}
                       for part in member.split("/")):
        raise ValueError(f"Invalid executable in {path.name}")
    return member, data


def manifest(directory, version, expires):
    if not re.fullmatch(r"(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)", version):
        raise ValueError("The manifest requires a stable version.")
    deadline = datetime.strptime(expires, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)
    if len(expires) != 20 or deadline <= datetime.now(timezone.utc):
        raise ValueError("The manifest needs a future UTC expiry.")
    targets = []
    for triple, floor in FLOORS.items():
        path = directory / archive_name(triple)
        data = path.read_bytes()
        digest = sha256(data).hexdigest()
        if path.with_name(path.name + ".sha256").read_text().split()[0] != digest:
            raise ValueError(f"Archive checksum mismatch for {triple}")
        member, executable = image(path)
        if max(len(data), len(executable)) > 512 * 1024**2:
            raise ValueError(f"Oversized archive for {triple}")
        targets.append(dict(triple=triple, min_os=floor, asset=path.name, bytes=len(data),
                            sha256=digest, executable=member, exe_bytes=len(executable),
                            exe_sha256=sha256(executable).hexdigest()))
    payload = dict(schema=1, repo=REPO, channel="stable", tag="v" + version,
                   version=version, expires=expires, targets=targets)
    return json.dumps(payload, separators=(",", ":")).encode()


def verify(directory, version, public):
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey

    raw = (directory / NAME).read_bytes()
    Ed25519PublicKey.from_public_bytes(public).verify((directory / (NAME + ".sig")).read_bytes(), raw)
    if raw != manifest(directory, version, json.loads(raw)["expires"]):
        raise ValueError("The signed bytes do not match the final archives.")
    print("Verified", sha256(raw).hexdigest(), len(FLOORS), "targets")


def published(tag, directory):
    if tag != "v" + VERSION or not re.fullmatch(r"v\d+\.\d+\.\d+", tag):
        raise ValueError("The tag must match the stable workspace version.")
    public = bytes.fromhex((ROOT / "tools/release-public.hex").read_text().strip())
    names = [NAME, NAME + ".sig"]
    for target in FLOORS:
        names.extend([archive_name(target), archive_name(target) + ".sha256"])
    subprocess.run(["gh", "release", "download", tag, "--repo", REPO, "--dir", directory,
                    *(arg for name in names for arg in ("--pattern", name))], check=True, timeout=600)
    verify(directory, VERSION, public)
    target = {"Linux": "x86_64-unknown-linux-gnu", "Darwin": "aarch64-apple-darwin",
              "Windows": "x86_64-pc-windows-msvc"}[platform.system()]
    import sys
    subprocess.run([sys.executable, ROOT / "crates/scriptorium/tests/dist-archive.py",
                    directory, target], check=True)
    print(platform.platform(), VERSION, target, directory)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["prepare", "verify"])
    parser.add_argument("directory", type=Path)
    parser.add_argument("--expires")
    args = parser.parse_args()
    if args.command == "prepare":
        if not args.expires:
            parser.error("Preparation requires --expires.")
        raw = manifest(args.directory, VERSION, args.expires)
        with (args.directory / NAME).open("xb") as output:
            output.write(raw)
        print(sha256(raw).hexdigest(), len(FLOORS), "targets")
    else:
        verify(args.directory, VERSION, bytes.fromhex((ROOT / "tools/release-public.hex").read_text()))
