# Installing the native CLI

Scriptorium 1.0 is a native executable. The themes, fonts, math and web
resources travel with it. You only need Python or another interpreter when your
document asks to execute a block that uses it. You can render with
`--no-execute` or read recorded results with `--frozen`.

The current candidate is version 1.0.0-rc.1. It is a release candidate under
qualification: no 1.0 release, published binary archive, installer release or
crates.io package is available yet. Distribution workflows build private
staged artifacts for testing.

| Target | Minimum runtime |
| --- | --- |
| Linux x86-64 | Kernel 6.8.0, glibc 2.35 and the Ubuntu 22.04 `libgcc-s1` and `libfontconfig1` packages with their dependencies |
| macOS arm64 | macOS 15.8.3 and its system libraries |
| Windows x86-64 | Windows build 10.0.20348 and its system DLLs |

## Install from a repository checkout

From the repository root, using the Rust toolchain pinned in
`rust-toolchain.toml` (Rust 1.100.1):

```bash
cargo install --locked --path crates/scriptorium
```

Use the same `--root` if you installed with a custom root.

You need a native C compiler and linker. On Linux, install `pkg-config` and the
fontconfig development headers before building, for example:

```bash
sudo apt-get install pkg-config libfontconfig1-dev build-essential
```

macOS builds use the Xcode command-line tools; Windows builds use the MSVC build
tools and Windows SDK that the Rust toolchain requires.

The repository vendors its renderer under `vendor/umbruch`. It keeps three
documented patches in `vendor/umbruch/PATCH.md`: per-grapheme font fallback,
sizing on page-width changes, and justification with non-wrapping whitespace.
The lockfile resolves those local packages, so a repository build includes the
patched renderer rather than a stock registry copy. crates.io publication and
independent registry installation are deferred; do not use
`cargo install scriptorium-cli` as those patches are not published there.

## Release archives and installers

When a 1.0 release is published, verify its published checksums with your usual
release authentication procedure. Unpack a verified archive to use the executable
directly, or run the matching Shell or PowerShell installer to install into
`~/.scriptorium/bin`. An installer protects existing files in that destination.
Check which executable your shell resolves after installation.

## Moving from the Python CLI

Install the native binary separately and keep the original environment. Check
`command -v scriptorium` on Unix or `Get-Command scriptorium -All` in PowerShell,
then run `scriptorium --version`. Repeat the resolution check inside any
virtual environment used by your existing build. Existing `render` and
`tangle` calls and document inputs still apply. To roll back the migration, put
the old environment first on PATH again.

## Updates and removal

An installer-managed installation can run `scriptorium self update` only when
the binary contains a release verification key and a stable release is
published. The 1.0.0-rc.1 test builds do not contain a release key, so
`scriptorium self update` exits with status 2 without changing any files. The
command checks only the latest stable release. A Windows result of 3 means the
helper is waiting for the invoking process to exit. Repeat the command when the
helper finishes to receive the outcome. Reinstall an independently verified
earlier archive to roll back deliberately.

A Cargo-owned installation also refuses `scriptorium self update` with status 2
and reports that Cargo owns the executable. Upgrade it by rerunning
`cargo install --locked --path crates/scriptorium` from the repository root,
using the same root (`--root`) if you customized it. Upgrade a Homebrew
installation with `brew upgrade scriptorium`. Replace manually unpacked
archives with a separately verified archive.

To remove an installer-managed installation, wait for any pending update to
finish, remove the Scriptorium installation directory and remove additions
to PATH made by the installer. To remove an unpacked installation, remove
its extracted files and any PATH entry you added. Use the owning package
manager to remove a managed binary.
