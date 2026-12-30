"""Exercise a real dist archive outside the checkout with no build tools on PATH."""

import hashlib
import os
import re
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import time
import zipfile
import uuid


def check_linkage(binary: Path) -> None:
    if sys.platform == "darwin":
        linked = subprocess.check_output(["otool", "-L", str(binary)], text=True)
        for line in linked.splitlines()[1:]:
            path = line.strip().split(" (", 1)[0]
            assert path.startswith(("/usr/lib/", "/System/Library/Frameworks/")), line
        print(linked, end="")
        load = subprocess.check_output(["otool", "-l", str(binary)], text=True)
        match = re.search(r"cmd LC_BUILD_VERSION\s+cmdsize \d+\s+platform \S+\s+minos (\S+)", load)
        assert match is not None, load
        print(f"Mach-O LC_BUILD_VERSION minos {match.group(1)}")


def windows_dependencies(output: str) -> dict[str, list[str]]:
    imports = {"direct": [], "delay": []}
    headings = {
        "Image has the following dependencies:": "direct",
        "Image has the following delay load dependencies:": "delay",
    }
    kind = None
    for line in output.splitlines():
        line = line.strip()
        if line.startswith("Image has the following"):
            kind = headings[line]
        elif not line or line == "Summary":
            continue
        elif re.fullmatch(r"[\w.-]+\.dll", line, re.IGNORECASE):
            assert kind is not None, line
            imports[kind].append(line.lower())
        elif line.lower().endswith(".dll") and not line.startswith("Dump of file "):
            raise AssertionError(f"Unrecognized dependency entry: {line}")
    return imports


def windows_linkage(binary: Path, observed: set[Path]) -> None:
    import ctypes
    from ctypes import wintypes

    assert sys.getwindowsversion()[:3] == (10, 0, 20348), sys.getwindowsversion()
    assert os.environ["PROCESSOR_ARCHITECTURE"] == "AMD64"
    checkout = subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=Path(__file__).resolve().parent, text=True,
    ).strip()
    print(f"Windows import audit: {sys.getwindowsversion()}, AMD64, "
          f"checkout={checkout}, event={os.environ.get('GITHUB_SHA', 'local')}, "
          f"run={os.environ.get('GITHUB_RUN_ID', 'local')}, "
          f"attempt={os.environ.get('GITHUB_RUN_ATTEMPT', 'local')}, "
          f"image={os.environ.get('ImageVersion', 'unknown')}")
    with binary.open("rb") as stream:
        print(f"Windows import audit executable SHA256 {hashlib.file_digest(stream, 'sha256').hexdigest()}")
    program_files = Path(os.environ["ProgramFiles(x86)"])
    vswhere = program_files / "Microsoft Visual Studio/Installer/vswhere.exe"
    tools = subprocess.check_output(
        [str(vswhere), "-latest", "-products", "*", "-find",
         r"VC\Tools\MSVC\**\bin\Hostx64\x64\dumpbin.exe"], text=True
    ).splitlines()
    assert tools, "The native Windows runner must provide MSVC dumpbin."

    stock = (Path(os.environ["SystemRoot"]) / "System32").resolve()
    loader = ctypes.WinDLL("kernel32", use_last_error=True)
    load_library = loader.LoadLibraryExW
    load_library.argtypes = [wintypes.LPCWSTR, wintypes.HANDLE, wintypes.DWORD]
    load_library.restype = wintypes.HMODULE
    get_filename = loader.GetModuleFileNameW
    get_filename.argtypes = [wintypes.HMODULE, wintypes.LPWSTR, wintypes.DWORD]
    get_filename.restype = wintypes.DWORD

    def stock_module(name, *, required):
        assert not re.match(r"(vcruntime|msvcp|msvcr|concrt|vcomp)\d", name), name
        # The native loader resolves API contracts to their actual host DLLs.
        # LOAD_LIBRARY_SEARCH_SYSTEM32 keeps the archive and runner tools off the search path.
        handle = load_library(name, None, 0x800)
        if not handle:
            error = ctypes.get_last_error()
            if not required and error == 126:  # ERROR_MOD_NOT_FOUND
                return None
            raise AssertionError(f"Windows system dependency unavailable: {name} ({error})")
        filename = ctypes.create_unicode_buffer(32768)
        assert 0 < get_filename(handle, filename, len(filename)) < len(filename), name
        resolved = Path(filename.value).resolve()
        assert resolved.parent == stock, (name, resolved)
        assert not re.match(r"(vcruntime|msvcp|msvcr|concrt|vcomp)\d",
                            resolved.name.lower()), resolved
        return resolved

    control = "scriptorium-nonexistent-system-dependency.dll"
    try:
        stock_module(control, required=True)
    except AssertionError as error:
        assert str(error) == f"Windows system dependency unavailable: {control} (126)"
        print(f"Windows missing dependency control rejected: {control}")
    else:
        raise AssertionError("Windows audit accepted a nonexistent system dependency")

    print(subprocess.check_output([tools[0], "/IMPORTS", str(binary)], text=True), end="")
    observed = {path.resolve() for path in observed} - {binary.resolve()}
    for path in observed:
        assert path.parent == stock, path
    pending = [*sorted(observed), binary]
    checked = set()
    resolved = {}
    while pending:
        image = pending.pop()
        if image in checked:
            continue
        checked.add(image)
        output = subprocess.check_output([tools[0], "/DEPENDENTS", str(image)], text=True)
        imports = windows_dependencies(output)
        if image == binary:
            assert imports["direct"], output
        for kind, names in imports.items():
            print(f"Windows {image.name} {kind} imports ({len(names)}): "
                  f"{', '.join(names) or '(none)'}")
            for name in names:
                # The CLI's own delay imports must resolve. For system DLLs,
                # probe optional delay imports but follow only required edges
                # and the DLLs actually loaded by the candidate during render.
                required = image == binary or kind == "direct"
                if name not in resolved:
                    host = stock_module(name, required=required)
                    if host is not None:
                        resolved[name] = host
                host = resolved.get(name)
                if host is None:
                    print(f"Windows {image.name} {kind}: {name} -> unavailable (OS delay import)")
                else:
                    if required:
                        pending.append(host)
                    print(f"Windows {image.name} {kind}: {name} -> {host}")
    print(f"Windows import closure: {len(checked) - 1} system DLLs, "
          f"{len(resolved)} resolved import names, {len(observed)} runtime modules")


def windows_runtime_modules(binary: Path, root: Path, env: dict[str, str]) -> set[Path]:
    import ctypes
    from ctypes import wintypes

    api = ctypes.WinDLL("psapi", use_last_error=True)
    api.EnumProcessModulesEx.argtypes = [
        wintypes.HANDLE, ctypes.POINTER(wintypes.HMODULE), wintypes.DWORD,
        ctypes.POINTER(wintypes.DWORD), wintypes.DWORD,
    ]
    api.EnumProcessModulesEx.restype = wintypes.BOOL
    api.GetModuleFileNameExW.argtypes = [
        wintypes.HANDLE, wintypes.HMODULE, wintypes.LPWSTR, wintypes.DWORD,
    ]
    api.GetModuleFileNameExW.restype = wintypes.DWORD
    (root / "abi.md").write_text(
        "\n\n\\newpage\n\n".join(f"# Runtime page {index}\n\nA formula $x^2 + 1$."
                                       for index in range(80)),
        encoding="utf-8",
    )
    observed = set()
    with subprocess.Popen(
        [str(binary), "render", "abi.md", "--no-execute"], cwd=root, env=env,
        text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    ) as renderer:
        deadline = time.monotonic() + 120
        try:
            while renderer.poll() is None and time.monotonic() < deadline:
                modules = (wintypes.HMODULE * 256)()
                needed = wintypes.DWORD()
                if api.EnumProcessModulesEx(int(renderer._handle), modules,
                                            ctypes.sizeof(modules), ctypes.byref(needed), 3):
                    count = needed.value // ctypes.sizeof(wintypes.HMODULE)
                    assert 0 < count <= len(modules), count
                    for module in modules[:count]:
                        filename = ctypes.create_unicode_buffer(32768)
                        length = api.GetModuleFileNameExW(int(renderer._handle), module,
                                                          filename, len(filename))
                        if length:
                            observed.add(Path(filename.value))
                time.sleep(0.02)
            stdout, stderr = renderer.communicate(timeout=10)
        finally:
            if renderer.poll() is None:
                renderer.kill()
        assert renderer.returncode == 0, (stdout, stderr)
    system = Path(env["SystemRoot"]).resolve()
    assert len(observed) > 1, observed
    for module in sorted(observed):
        resolved = module.resolve()
        assert resolved == binary.resolve() or resolved.is_relative_to(system), module
        assert not re.match(r"(vcruntime|msvcp)\d", module.name.lower()), module
        print(f"Loaded Windows module {resolved}")
    assert (root / "abi.pdf").read_bytes().startswith(b"%PDF-")
    return observed


def check(directory: Path, target: str) -> None:
    windows = target.endswith("-msvc")
    suffix = "zip" if windows else "tar.gz"
    archive = directory / f"scriptorium-cli-{target}.{suffix}"
    checksum = archive.with_name(f"{archive.name}.sha256").read_text().split()[0]
    with archive.open("rb") as stream:
        assert hashlib.file_digest(stream, "sha256").hexdigest() == checksum

    print(f"{target} archive SHA256 {checksum}")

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
        assert any(unpacked.rglob("LICENSE"))
        assert any(unpacked.rglob("THIRD-PARTY-NOTICES.txt"))
        check_linkage(binary)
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
                '(deny process-exec file-map-executable'
                ' (subpath "/opt/homebrew") (subpath "/Applications")'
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
            if windows:
                windows_linkage(binary, windows_runtime_modules(binary, root, env))

            def call(*args: str):
                return subprocess.run(
                    [*prefix, str(binary), *args], cwd=root, env=env, text=True,
                    capture_output=True, timeout=120,
                )

            def run(*args: str) -> str:
                output = call(*args)
                assert output.returncode == 0, (args, output.stdout, output.stderr)
                return output.stdout

            import dist_profile
            dist_profile.check(call, target)
            refusal = call("self", "update")
            assert refusal.returncode == 2, refusal
            reason = "Unknown or invalid installation" if dist_profile.STABLE else "no release public key"
            assert reason in refusal.stderr, refusal
            assert not (binary.parent / "scriptorium.install.json").exists()
            pending = binary.parent / ".scriptorium-update.json"
            pending.write_text("{}", encoding="utf-8")
            pending_before = pending.read_bytes()
            for verb in (("--version",), ("self", "update")):
                refused_state = call(*verb)
                assert refused_state.returncode == 2, refused_state
                if dist_profile.STABLE:
                    assert "no release public key" not in refused_state.stderr and refused_state.stderr
                else:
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
            assert "python" in unavailable.stderr, unavailable
            assert "execution.md:3" in unavailable.stderr, unavailable
            assert any(word in unavailable.stderr.lower() for word in
                       ("not found", "no such file", "cannot find")), unavailable
            run("render", "execution.md", "--no-execute")
            frozen = call("render", "execution.md", "--frozen")
            assert frozen.returncode == 0 and "python block not run yet" in frozen.stderr, frozen
            assert not (root / ".scriptorium/freeze.json").exists()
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
