# Installing the native CLI

Scriptorium 1.0 is a native executable. The themes, fonts, math and web
resources travel with it. You only need Python or another interpreter when your
document asks to execute a block that uses it. You can render with
`--no-execute` or read recorded results with `--frozen`.

The team is preparing 1.0.0 for manual installation. This version has no
automatic updates, signature service or update feed. The Rust executable
is the only supported engine. The [v0.14.0 tag](https://github.com/gia-uh/scriptorium/tree/v0.14.0)
preserves the retired Python implementation.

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

The repository vendors its renderer under `vendor/umbruch`. It keeps four
documented patches in `vendor/umbruch/PATCH.md`: per-grapheme font fallback,
sizing on page-width changes, justification with non-wrapping whitespace
and Unicode PDF destination names.
The lockfile resolves those local packages, so a repository build includes the
patched renderer rather than a stock registry copy. crates.io publication and
independent registry installation are deferred; do not use
`cargo install scriptorium-cli` as those patches are not published there.

## Release archives and installers

The release inventory `scriptorium-archives.json` records the tested Git
revision, version, byte counts and SHA-256 digests. Users check the inventory
digest against a trusted release record before relying on its contents.
The following commands calculate the archive digest on each platform.

```bash
sha256sum scriptorium-cli-x86_64-unknown-linux-gnu.tar.gz
shasum -a 256 scriptorium-cli-aarch64-apple-darwin.tar.gz
```

```powershell
Get-FileHash -Algorithm SHA256 .\scriptorium-cli-x86_64-pc-windows-msvc.zip
```

A matching archive can be unpacked in a new directory. Its executable must
match the inventory's `executable_sha256`. The Shell and PowerShell installers
also embed the expected archive digests. Users verify the installer checksum
before running it. The environment variable `SCRIPTORIUM_CLI_INSTALL_DIR`
selects a fresh destination. The installers refuse an existing binary.

## Moving from the Python CLI

Install the native binary separately and keep the original environment. Check
`command -v scriptorium` on Unix or `Get-Command scriptorium -All` in PowerShell,
then run `scriptorium --version`. Repeat the resolution check inside any
virtual environment used by your existing build. Existing `render` and
`tangle` calls and document inputs still apply. To roll back the migration, put
the old environment first on PATH again.

## Manual upgrades and recovery

Every `scriptorium self update` invocation exits with status 2 before network
access or installation changes. A manual upgrade or reinstall uses a fresh
directory and the same verification steps. Users check the new executable
with `scriptorium --version` and render a sample before switching PATH.
The previous directory remains available for rollback. Cargo users can
install from a verified checkout with a separate `--root`. Homebrew users
manage the verified formula through Homebrew.

## Frozen release evidence

A publisher runs the following command inside an isolated, immutable input
snapshot. The caller supplies the trusted policy separately from the document.
The CLI never executes a cell in this mode.

```bash
scriptorium render chapter.md --frozen --source-map report.json --freeze-policy approved.json
```

The version 1 report includes a `freeze` array per output in executable block
order. A preview without a policy still reports fingerprints. A trusted
producer can record them with a live render and a fresh source map. The
producer must independently account for the complete file sets. The CLI
does not discover arbitrary runtime dependencies. A publisher must reject
unknown dependencies and must never promote a document's own cache or
self-declared policy into evidence.

The policy has `version: 1` and an ordered `cells` array. Each required cell
contains the producer's exact `fingerprint` and `result_sha256` plus three
objects named `inputs`, `dependencies` and `outputs`. Each object maps relative
file paths under the document root to lowercase SHA-256 digests. An empty
object attests that the set is empty. A missing object fails verification.
The fingerprint binds the input, source file, executable block, previous
chain, actual program, interpreter arguments, execution settings and cache
key. The result digest covers the engine's compact JSON serialization of the
cache entry. The publisher preserves the original fingerprint because import
paths in legacy keys can depend on the execution root.

An owner can authorize an omission with a cell containing only `identity`
(the exact `fingerprint.identity` object, including the zero-based block,
file occurrence, path, line and both source digests) and a nonempty
`source_only` reason. The engine skips result lookup for that cell, shows
the code even with echo disabled and marks the omission. A source change
invalidates the authorization.

The caller requires exit zero, report version 1, `success`, `releasable`,
the expected input and output identities and independently checked diagnostics.
Only informational `source_only` and `print_css_fallback` diagnostics qualify.
The latter identifies the bundled print-color-adjust and flow-root fallback
messages. The caller rejects every other code, including unknown codes.
A successful preview can report `missing_result`, `empty_result`,
`execution_failed`, `invalid_exception`, `fingerprint_mismatch`,
`freeze_count_mismatch`, `live` or `unverified_dependencies`. Each blocks release.
