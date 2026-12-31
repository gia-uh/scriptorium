---
when: preparing a native release or verifying its manual distribution
---

# Native releases

The coordinator creates a release branch from green main and submits a PR
against that branch. The version change covers the workspace, exact internal
crate constraints, both Cargo lockfiles, release inventory and changelog.
The Python environment contains test dependencies only.

The PR checks and the release push use the actual candidate SHA. The release
push also runs browser tests and the full native selector in
`tools/README.md`. The PDF job builds the standalone consumer with its own
lockfile. The combined job checks every archive and build manifest before
generating the installers. The three installation jobs use those exact
installers and a local mirror. Missing evidence for an asset blocks its
distribution. A runner allocation failure provides no evidence about the asset.

The operator keeps the three archives, their individual checksums, the
combined Shell and PowerShell installers, the Homebrew formula and
`scriptorium-archives.json` from the same tested run. A separate verifier
checks the inventory from the matching checkout before any release.

```bash
python3 tools/native_release.py verify /path/to/distribution
```

The operator compares the inventory digest with the recorded build output.
A checksum detects changed bytes. The manual release has no signing service
or automatic upgrade feed. Tagging and publication require separate approval.
