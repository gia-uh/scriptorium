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
        local_sources = {
            item["name"]: item
            for item in graph["packages"]
            if item["name"] in (
                "umbruch", "umbruch_derive", "umbruch_paginate", "umbruch_usvg"
            )
        }
        assert set(local_sources) == {
            "umbruch", "umbruch_derive", "umbruch_paginate", "umbruch_usvg"
        }
        renderer_source = Path(local_sources["umbruch"]["manifest_path"]).parent.resolve()
        assert renderer_source == (repo / "vendor" / "umbruch").resolve()
        for name, item in local_sources.items():
            assert item.get("source") is None, name
            source = Path(item["manifest_path"]).parent
            target = vendor / f"{name}-{item['version']}"
            if target.exists():
                shutil.rmtree(target)
            nested = {"umbruch_derive", "umbruch_paginate", "svg"}
            is_main = name == "umbruch"
            shutil.copytree(
                source, target,
                ignore=lambda directory, names, main=is_main: (
                    [entry for entry in names if entry in nested]
                    if main and Path(directory).resolve() == renderer_source
                    else []
                ),
            )
            if is_main:
                # Cargo packaging strips local path keys from registry dependencies.
                manifest = (target / "Cargo.toml").read_text(encoding="utf-8")
                for suffix in [
                    ", path = \"./umbruch_derive\"",
                    ", path = \"./umbruch_paginate\"",
                    ', path = "svg"',
                ]:
                    assert suffix in manifest, suffix
                    manifest = manifest.replace(suffix, "")
                (target / "Cargo.toml").write_text(manifest, encoding="utf-8")
            files = {
                file.relative_to(target).as_posix(): sha(file)
                for file in target.rglob("*")
                if file.is_file() and file.name != ".cargo-checksum.json"
            }
            checksum = hashlib.sha256(
                json.dumps(files, sort_keys=True, separators=(",", ":")).encode()
            ).hexdigest()
            (target / ".cargo-checksum.json").write_text(
                json.dumps({"files": files, "package": checksum}, sort_keys=True),
                encoding="utf-8",
            )

        # Cargo normalizes path dependencies to registry entries in a .crate.
        # Supply the local renderer source in the isolated local index.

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
        import dist_profile
        dist_profile.check(lambda *args: subprocess.run([binary, *args], cwd=root, env=env,
                           capture_output=True, text=True, timeout=30), "x86_64-unknown-linux-gnu")
        assert f"scriptorium {dist_profile.VERSION}" in command(
            [binary, "--version"], cwd=root, env=env, log=evidence / "version.log",
        )
        test_env = dict(env, CARGO_INSTALL_ROOT=str(install_root), PATH="")
        ownership_output = command(
            [binary, "self", "update"], cwd=root, env=test_env,
            log=evidence / "ownership.log", expected=2,
        )
        assert ("Cargo owns this executable. Run cargo install --locked "
                "--path crates/scriptorium from the repository root "
                "(use the same root if customized).") in ownership_output
        assert "cargo install --locked scriptorium-cli" not in ownership_output
        assert not (binary.parent / "scriptorium.install.json").exists()
        (evidence / "installed.sha256").write_text(sha(binary) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve())
