"""Create actual Cargo packages and install the CLI from its unpacked .crate."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def command(args, *, cwd, log, env=None, expected=0):
    output = subprocess.run(
        [str(arg) for arg in args], cwd=cwd, env=env, text=True,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=3000,
    )
    log.write_text(output.stdout, encoding="utf-8")
    if output.returncode != expected:
        raise RuntimeError(f"{args[0]} returned {output.returncode}, expected {expected}\n{output.stdout}")
    return output.stdout


def unpack(archive, directory):
    with tarfile.open(archive, "r:gz") as stream:
        stream.extractall(directory, filter="data")
    return directory / archive.stem


def vendor_package(source, checksum):
    file_hashes = {
        file.relative_to(source).as_posix(): sha(file)
        for file in source.rglob("*")
        if file.is_file() and file.name != ".cargo-checksum.json"
    }
    (source / ".cargo-checksum.json").write_text(
        json.dumps({"files": file_hashes, "package": checksum}, sort_keys=True),
        encoding="utf-8",
    )


def main(evidence):
    repo = Path.cwd()
    evidence.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="scriptorium-cargo-") as directory:
        root = Path(directory).resolve()
        vendor = root / "vendor"
        command(
            ["cargo", "vendor", "--locked", "--versioned-dirs", vendor],
            cwd=repo, log=evidence / "vendor.log",
        )
        config = root / "cargo-source.toml"
        config.write_text(
            '[source.crates-io]\nreplace-with = "draft-packages"\n'
            f'[source.draft-packages]\ndirectory = {json.dumps(str(vendor))}\n',
            encoding="utf-8",
        )
        graph = json.loads(command(
            ["cargo", "metadata", "--locked", "--format-version", "1"],
            cwd=repo, log=root / "cargo-metadata.json",
        ))
        (renderer,) = [item for item in graph["packages"] if item["name"] == "umbruch"]
        assert renderer["source"].endswith("#834af439f219a81342b7b5bfd6cc98b4c6f53229")
        fonts = "resources/fonts/bundled"
        renderer_source = Path(renderer["manifest_path"]).parent
        # The pinned renderer's package file filters omit its embedded font
        # directory. Copy the exact Git blobs into the ephemeral vendor source.
        pinned_fonts = subprocess.check_output(
            ["git", "-C", str(renderer_source), "archive", "HEAD", fonts],
            cwd=root,
        )
        import io
        with tarfile.open(fileobj=io.BytesIO(pinned_fonts), mode="r:") as stream:
            stream.extractall(vendor / "umbruch-0.9.1", filter="data")

        # Cargo normalizes Git dependencies to registry entries in a .crate.
        # Supply the exact pinned renderer source in the isolated local index.
        for package in (
            "umbruch-0.9.1", "umbruch_derive-0.1.0",
            "umbruch_paginate-0.1.0", "umbruch_usvg-0.50.0",
        ):
            metadata = vendor / package / ".cargo-checksum.json"
            contents = json.loads(metadata.read_text(encoding="utf-8"))
            assert contents["package"] is None, package
            if package == "umbruch-0.9.1":
                for file in (metadata.parent / fonts).rglob("*"):
                    if file.is_file():
                        relative = file.relative_to(metadata.parent).as_posix()
                        assert sha(file) == sha(renderer_source / relative), relative
                        contents["files"][relative] = sha(file)
            contents["package"] = hashlib.sha256(
                json.dumps(contents["files"], sort_keys=True, separators=(",", ":")).encode()
            ).hexdigest()
            metadata.write_text(json.dumps(contents, sort_keys=True), encoding="utf-8")

        env = dict(os.environ, CARGO_TARGET_DIR=str(root / "target"), CARGO_INCREMENTAL="0")
        for package in ("scriptorium-core", "scriptorium-pdf", "scriptorium-cli"):
            command(
                ["cargo", "--config", config, "package", "--offline", "--no-verify", "-p", package],
                cwd=repo, env=env, log=evidence / f"{package}-package.log",
            )
            (archive,) = (root / "target/package").glob(f"{package}-*.crate")
            checksum = sha(archive)
            (evidence / f"{package}.sha256").write_text(
                f"{checksum}  {archive.name}\n", encoding="utf-8",
            )
            shutil.copyfile(archive, evidence / archive.name)
            source = unpack(archive, vendor)
            vendor_package(source, checksum)
        cli = unpack(archive, root)
        install_root = root / "install"
        command(
            ["cargo", "--config", config, "install", "--locked", "--offline",
             "--path", cli, "--root", install_root],
            cwd=root, env=env, log=evidence / "install.log",
        )
        binary = install_root / "bin" / ("scriptorium.exe" if os.name == "nt" else "scriptorium")
        assert "scriptorium 1.0.0-rc.1" in command(
            [binary, "--version"], cwd=root, env=env, log=evidence / "version.log",
        )
        test_env = dict(env, CARGO_INSTALL_ROOT=str(install_root), PATH="")
        assert "Cargo owns this executable" in command(
            [binary, "self", "update"], cwd=root, env=test_env,
            log=evidence / "ownership.log", expected=2,
        )
        assert not (binary.parent / "scriptorium.install.json").exists()
        (evidence / "installed.sha256").write_text(sha(binary) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve())
