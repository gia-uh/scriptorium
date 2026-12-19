# Installing the native CLI

Scriptorium 1.0 ships as a native executable. The themes, fonts, math and
web resources travel with it. You only need Python or another interpreter
when your document asks to execute a block that uses it. You can render with
`--no-execute` or read recorded results with `--frozen`.

| Target | Minimum runtime |
| --- | --- |
| Linux x86-64 | Kernel 6.8.0, glibc 2.35 and the Ubuntu 22.04 `libgcc-s1` and `libfontconfig1` packages with their dependencies |
| macOS arm64 | macOS 15.8.3 and its system libraries |
| Windows x86-64 | Windows build 10.0.20348 and its system DLLs |

The 1.0 release candidate uses private test artifacts. Use the published
checksums and your usual release authentication procedure when a release
becomes available. Unpack a verified archive to use the executable directly,
or run the matching Shell or PowerShell installer to install into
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

An installer-managed installation can run `scriptorium self update` when the
binary contains a release verification key. The command checks only the
latest stable release. A Windows result of 3 means the helper is waiting for
the invoking process to exit. Repeat the command when the helper finishes to
receive the outcome. Reinstall an independently verified earlier archive to
roll back deliberately.

Upgrade a Homebrew installation with `brew upgrade scriptorium`. Upgrade a
Cargo installation with `cargo install --locked scriptorium-cli` once the
package is available. Replace manually unpacked archives with a separately
verified archive.

To remove an installer-managed installation, wait for any pending update to
finish, remove the Scriptorium installation directory and remove additions
to PATH made by the installer. To remove an unpacked installation, remove
its extracted files and any PATH entry you added. Use the owning package
manager to remove a managed binary.
