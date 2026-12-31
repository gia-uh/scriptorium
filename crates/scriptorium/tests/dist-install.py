"""Install the combined release from a loopback mirror on the target OS."""

from functools import partial
from hashlib import sha256
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from threading import Thread

import dist_profile


def check(binary, expected, env):
    assert sha256(binary.read_bytes()).hexdigest() == expected
    dist_profile.check(lambda *args: subprocess.run(
        [binary, *args], env=env, cwd=binary.parent, capture_output=True, text=True, timeout=30
    ), binary)


def brew_install(directory, archive, root, expected):
    def brew(*args):
        return subprocess.check_output([prefix / "bin/brew", *args], env=env, cwd=root,
                                       text=True, timeout=600).strip()

    source = subprocess.check_output(["brew", "--repository"], text=True).strip()
    prefix = root / "isolated-homebrew"
    subprocess.run(["git", "clone", "--local", "--no-hardlinks", source, prefix], check=True)
    home = root / "home"
    home.mkdir()
    env = dict(os.environ, HOME=str(home), HOMEBREW_CACHE=str(root / "cache"),
               HOMEBREW_LOGS=str(root / "logs"), HOMEBREW_TEMP=str(root / "tmp"),
               HOMEBREW_NO_ANALYTICS="1", HOMEBREW_NO_AUTO_UPDATE="1",
               HOMEBREW_NO_INSTALL_FROM_API="1", HOMEBREW_NO_INSTALL_CLEANUP="1",
               HOMEBREW_NO_AUTOREMOVE="1", PATH=f"{prefix / 'bin'}:{os.environ['PATH']}")
    for variable in ("HOMEBREW_PREFIX", "HOMEBREW_CELLAR", "HOMEBREW_REPOSITORY"):
        env.pop(variable, None)
    brew("tap-new", "--no-git", "draft/staging")
    tap = Path(brew("--repository", "draft/staging"))
    assert tap.is_relative_to(prefix)
    (tap / "Formula").mkdir(exist_ok=True)
    shutil.copyfile(directory / "scriptorium.rb", tap / "Formula/scriptorium.rb")
    formula = "draft/staging/scriptorium"
    # The preceding verification binds this exact formula to the build inventory.
    brew("trust", "--formula", formula)
    cache = Path(brew("--cache", "--build-from-source", formula))
    assert cache.is_relative_to(root)
    cache.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(archive, cache)
    brew("install", "--build-from-source", formula)
    binary = prefix / "bin/scriptorium"
    assert binary.resolve().is_relative_to(prefix / "Cellar/scriptorium")
    check(binary, expected, env)
    brew("uninstall", "--force", "--formula", "--ignore-dependencies", formula)
    assert not binary.exists()


def exercise(directory, target, root):
    report = json.loads((directory / "scriptorium-archives.json").read_bytes())
    row = report["archives"][target]
    archive = directory / row["file"]
    assert sha256(archive.read_bytes()).hexdigest() == row["sha256"]
    windows = target.endswith("msvc")
    mirror = root / "mirror"
    mirror.mkdir()
    served = mirror / archive.name
    handler = partial(SimpleHTTPRequestHandler, directory=mirror)
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        Thread(target=server.serve_forever, daemon=True).start()
        url = f"http://127.0.0.1:{server.server_port}"
        env = dict(os.environ, HOME=str(root), USERPROFILE=str(root), CARGO_HOME=str(root / "cargo"),
                   SCRIPTORIUM_CLI_NO_MODIFY_PATH="1", SCRIPTORIUM_CLI_DOWNLOAD_URL=url)
        command = (["pwsh", "-NoProfile", "-File", directory / "scriptorium-cli-installer.ps1"]
                   if windows else ["sh", directory / "scriptorium-cli-installer.sh"])

        def install(name, success):
            dest = root / name
            env["SCRIPTORIUM_CLI_INSTALL_DIR"] = str(dest)
            result = subprocess.run(command, cwd=root, env=env, timeout=120)
            assert (result.returncode == 0) == success, (name, result)
            return dest / ("scriptorium.exe" if windows else "scriptorium")

        served.write_bytes(b"corrupt")
        assert not install("corrupt", False).exists()
        shutil.copyfile(archive, served)
        binary = install("first", True)
        check(binary, row["executable_sha256"], env)
        modified = binary.stat().st_mtime_ns
        install("first", False)
        assert binary.stat().st_mtime_ns == modified
        check(install("reinstall", True), row["executable_sha256"], env)
        check(binary, row["executable_sha256"], env)
        server.shutdown()
    if sys.platform == "darwin":
        # Homebrew rejects its executable in the sandbox-writable Darwin TMPDIR.
        parent = os.environ.get("RUNNER_TEMP", Path.home())
        with tempfile.TemporaryDirectory(prefix="scriptorium-brew-", dir=parent) as scratch:
            brew_install(directory, archive, Path(scratch).resolve(), row["executable_sha256"])
    print(report["revision"], target, report["version"], row, "manual install and reinstall passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as scratch:
        exercise(Path(sys.argv[1]).resolve(), sys.argv[2], Path(scratch).resolve())
