"""Record and independently verify the exact manual distribution from one commit."""

import argparse
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import tarfile
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[1]
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
TARGETS = tomllib.loads((ROOT / "dist-workspace.toml").read_text())["dist"]["targets"]
INSTALLERS = ["scriptorium-cli-installer.sh", "scriptorium-cli-installer.ps1", "scriptorium.rb"]
NAME = "scriptorium-archives.json"


def archive_name(target):
    suffix = "zip" if target.endswith("msvc") else "tar.gz"
    return f"scriptorium-cli-{target}.{suffix}"


def fingerprint(path):
    return {"sha256": sha256(path.read_bytes()).hexdigest(), "bytes": path.stat().st_size}


def executable(archive):
    if archive.suffix == ".zip":
        with zipfile.ZipFile(archive) as source:
            member, = [name for name in source.namelist() if Path(name).name == "scriptorium.exe"]
            return source.read(member)
    with tarfile.open(archive, "r:gz") as source:
        member, = [entry for entry in source if entry.isfile() and Path(entry.name).name == "scriptorium"]
        return source.extractfile(member).read()


def archive_record(directory, target):
    path = directory / archive_name(target)
    record = fingerprint(path)
    if path.with_name(path.name + ".sha256").read_text().split()[0] != record["sha256"]:
        raise ValueError(f"The checksum does not match {path.name}.")
    image = executable(path)
    if not image:
        raise ValueError(f"The executable in {path.name} is empty.")
    return dict(record, file=path.name, executable_sha256=sha256(image).hexdigest())


def manifest(directory, revision):
    archives = {target: archive_record(directory, target) for target in TARGETS}
    for target, record in archives.items():
        windows = target.endswith("msvc")
        for name in ([INSTALLERS[1]] if windows else [INSTALLERS[0], INSTALLERS[2]]):
            text = (directory / name).read_text()
            if record["sha256"] not in text or record["file"] not in text or f"v{VERSION}" not in text:
                raise ValueError(f"The installer {name} does not identify {target}.")
    return dict(version=VERSION, revision=revision, archives=archives,
                installers={name: fingerprint(directory / name) for name in INSTALLERS})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["prepare", "verify"])
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    path = args.directory / NAME
    report = manifest(args.directory, revision)
    if args.command == "prepare":
        with path.open("x", encoding="utf-8", newline="\n") as output:
            json.dump(report, output, indent=2)
            output.write("\n")
    elif json.loads(path.read_bytes()) != report:
        raise ValueError("The assets differ from the recorded revision or checksums.")
    print(revision, VERSION, fingerprint(path)["sha256"], len(TARGETS), "archives", len(INSTALLERS), "installers")


if __name__ == "__main__":
    main()
