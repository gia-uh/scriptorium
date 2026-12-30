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

The repository vendors its renderer under `vendor/umbruch`. It keeps four
documented patches in `vendor/umbruch/PATCH.md`: per-grapheme font fallback,
sizing on page-width changes, justification with non-wrapping whitespace
and Unicode PDF destination names.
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

## Candidate and release checks

The Linux archive job records the head revision, binary SHA-256, elapsed time,
free disk, command output and outstanding cases in the candidate-evidence
artifact. The following commands run from a full checkout with a locked Python
environment and a freshly extracted candidate.

```bash
uv run --locked python tools/qualify.py changed --binary /path/to/scriptorium --output evidence
uv run --locked python tools/qualify.py full --binary /path/to/scriptorium --output release-evidence
```

The release push runs the second command alongside the compiler, freeze,
browser, installer and platform jobs. The selector preserves raw differences
against the pinned oracle. External cases remain pending until independently
verified. The public jobs alone cannot certify complete coverage.

The workspace version selects a keyless candidate or stable production
profile. Stable checks require the approved 32-byte public key as hexadecimal
in `tools/release-public.hex` and the same key embedded in the transport.
The staging suite uses separate ephemeral keys and loopback origins. Each
distribution archive has a matching .sha256 file. The combined job prepares
unsigned metadata from all three final archives. An authorized external signer
signs the exact bytes and returns a raw 64-byte signature beside the manifest
as `scriptorium-update-v1.json.sig`. The operator verifies the final directory
before publication. Each clean target repeats the published check after the
approved release. The published upgrade and interruption drills additionally
require a separately prepared earlier installation with the same trust root.

```bash
uv run --with cryptography==46.0.5 python tools/native_release.py verify target/distrib
uv run --with cryptography==46.0.5 python tools/qualify.py published --tag v1.0.0 --drills evidence --output fetched
```

### Production drill evidence

The published selector runs from the tagged checkout on each clean target.
It verifies the downloaded files and runs the local archive checks. It also
requires signed observations from separate production drills on all three
targets. The release coordinator pins the independent witness's 32-byte
Ed25519 public key as hex in `tools/drill-public.hex` before tagging. The
witness reviews the actual commands and results on the disposable hosts,
removes private data and signs the exact UTF-8 bytes of `evidence/drills.json`.
The raw signature goes in `evidence/drills.json.sig`. Staging runs and PR
archives cannot substitute for these observations.

The JSON object has schema `scriptorium-drills-v1`, the full commit SHA in
`revision`, the release `tag`, and lowercase SHA-256 fields `public_sha256`,
`manifest_sha256` and `signature_sha256` for the raw production public key,
published manifest and detached signature. Its `hosts` object maps each
manifest target triple to the following fields.

* `system` records the OS and version. `installer_sha256` identifies the
  downloaded shell or PowerShell installer.
* `previous` records `version`, `exe_sha256` and `receipt_sha256` for an
  earlier stable build prepared with the production key and installer receipt.
* `cases` maps each name below to its sanitized `command`, observed `output`,
  integer `status` and `sha256`. Each digest identifies the resulting
  executable unless the table specifies a different object.

| Case | Status | Observation |
| --- | --- | --- |
| `clean_install` | 0 | The published installer puts the signed image in a clean prefix. |
| `output_replay` | 0 | The installed CLI passes the changed selector and output checks. |
| `previous_production` | 0 | The previous image's internal update probe reports production origins and the same `public_sha256`. |
| `native_fetch` | 0 | The observer verifies the native client's downloaded archive digest and records the fetched `manifest_sha256` and `signature_sha256` during the upgrade. |
| `upgrade` | 0 or 3 | The older client's self update installs the signed image. Windows reports 3 and the witness records the starting image digest at handoff. |
| `pending_completion` | 0 | The Windows client consumes the helper result and reports the new image. |
| `interrupted_recovery` | 0 | The witness interrupts a separate update after journal creation and verifies that restart completes installation. |
| `verified_reinstall` | 0 | The operator reinstalls from the verified published archive and checks the resulting image. |
| `invalid_signature` | 1 | An isolated invalid signature leaves the previous image and its `receipt_sha256` unchanged. |

The witness includes the interruption and recovery transcript in one output.
The selector retains the signed report beside the downloaded archives.
The synthetic test in `tests/test_native_release.py` constructs a complete
example and checks that every missing case stops verification.
