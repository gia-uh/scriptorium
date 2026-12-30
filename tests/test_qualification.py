"""Public inventory checks run without a browser or a Rust build."""

import json
from pathlib import Path
import runpy

import pytest
import yaml


ROOT = Path(__file__).resolve().parents[1]
tool = runpy.run_path(str(ROOT / "tools/qualify.py"))
manifest = tool["load_manifest"](tool["MANIFEST"])
cases = {row["id"]: row for row in manifest["cases"]}
release = "github.event_name == 'push' && startsWith(github.ref, 'refs/heads/release/')"


def test_case_deletion_breaks_pin(tmp_path):
    path = tmp_path / "manifest.json"
    path.write_text(json.dumps({**manifest, "cases": manifest["cases"][:-1]}))
    with pytest.raises(ValueError, match="SHA-256"):
        tool["load_manifest"](path)


def test_matrix_sources():
    assert len(cases) == len(manifest["cases"])
    examples = ROOT / "examples"
    commands = runpy.run_path(str(ROOT / "tools/compare_cli.py"))["example_commands"]
    for folder, args, expected in commands(examples):
        if expected == 2:
            assert cases["absent-output"]["source"] == "examples/html-book"
        elif args[0] == "tangle":
            assert cases[f"tangle/{Path(args[1]).stem}"]["source"] == f"examples/{args[1]}"
        elif folder == ".":
            assert cases[Path(args[1]).with_suffix(".pdf").name]["source"] == f"examples/{args[1]}"
        else:
            assert any(row["source"] == f"examples/{folder}" for row in cases.values())
    assert {name for name in cases if name.endswith(".pdf")} == {
        *(p.with_suffix(".pdf").name for p in examples.glob("*.md")),
        "book/book.pdf", "docs-site/sound.pdf", "html-book/book.pdf", "html-book/book-a5.pdf",
    }
    freeze = runpy.run_path(str(ROOT / "crates/scriptorium/tests/freeze_compat.py"))
    assert {f"freeze/{name}" for name, _, _ in freeze["CASES"]} == {
        name for name in cases if name.startswith("freeze/")
    }


def test_seeded_book(tmp_path):
    counts = tool["fixtures"](tmp_path, manifest["seed"])
    book = tmp_path / "long-book"
    files = yaml.safe_load((book / "scriptorium.yaml").read_text())["files"]
    assert len(files) == counts["chapters"] >= 30
    chapters = [(book / name).read_text() for name in files]
    assert sum(len(text.split()) for text in chapters) >= counts["words"] >= 100000
    assert all("## Measurements" in text for text in chapters)
    for i in [0, 14, -1]:
        assert "@chap-1, @chap-15 and @chap-30" in chapters[i]
    assert tool["measure"](book)["sha256"] == cases["long-book"]["input_sha256"]


def workflow(name, branches):
    path = f".github/workflows/{name}.yml"
    data = yaml.load((ROOT / path).read_text(), Loader=yaml.BaseLoader)
    assert data["on"] == {"pull_request": "", "push": {"branches": branches}}
    tool["check_workflow"](ROOT / path, [c for c in cases.values() if c["source"] == path])
    return data


@pytest.mark.parametrize("job, removed", [
    ("test", "3.13"),
    ("test", "3.12"),
    ("test", "uv run pytest -q\n"),
    ("native-pdf", "cargo test --locked --workspace"),
    ("native-core", "python crates/scriptorium-core/tests/compare.py"),
    ("native-dev", "python -B crates/scriptorium/tests/dev-browser.py"),
    ("archives", "python crates/scriptorium/tests/dist-update.py"),
    ("cargo-package", "python crates/scriptorium/tests/dist-cargo.py"),
    ("linux-offline", "bash crates/scriptorium/tests/dist-smoke.sh"),
    ("combined-installers", "sh -n target/distrib/scriptorium-cli-installer.sh"),
])
def test_workflow_omission(tmp_path, job, removed):
    source = cases[job]["source"]
    data = yaml.load((ROOT / source).read_text(), Loader=yaml.BaseLoader)
    definition = data["jobs"][job]
    if removed in ("3.12", "3.13"):
        definition["strategy"]["matrix"]["python"].remove(removed)
    else:
        step, = [s for s in definition["steps"] if removed in s.get("run", "")]
        step["run"] = step["run"].replace(removed, "")
    path = tmp_path / "workflow.yml"
    path.write_text(yaml.safe_dump(data))
    with pytest.raises(ValueError, match=f"(matrix changed for|command in) {job}"):
        tool["check_workflow"](path, [c for c in cases.values() if c["source"] == source])


def test_browser_release_only():
    jobs = workflow("tests", ["main", "release/**"])["jobs"]
    steps = jobs["native-dev"]["steps"]
    browser, = [s for s in steps if "dev-browser.py" in s.get("run", "")]
    assert browser["if"] == f"runner.os == 'Linux' && {release}"
    assert [s["if"] for s in jobs["test"]["steps"] if "pytest" in s.get("run", "")] == [
        f"!({release})", release,
    ]
    assert [r["runner"] for r in jobs["native-dev"]["strategy"]["matrix"]["include"]] == [
        "ubuntu-22.04", "macos-15", "windows-2022",
    ]


def test_distribution_revision_and_platforms():
    data = workflow("native-distribution", ["release/**"])
    sha = "${{ github.event.pull_request.head.sha || github.sha }}"
    assert data["env"]["EXPECTED_HEAD"] == sha
    jobs = data["jobs"]
    for job in jobs.values():
        checkout = job["steps"][0]
        assert checkout["with"]["ref"] == sha
        assert checkout["with"]["persist-credentials"] == "false"
        assert any('test "$(git rev-parse HEAD)" = "$EXPECTED_HEAD"' in s.get("run", "")
                   for s in job["steps"])
    offline = jobs["linux-offline"]["steps"]
    runtime = next(i for i, step in enumerate(offline) if "dist-linux-offline.sh" in step.get("run", ""))
    assert any(step.get("uses") == "actions/setup-python@v5" and "if" not in step
               and step["with"]["python-version"] == "3.12" for step in offline[:runtime])
    assert jobs["linux-offline"]["strategy"]["matrix"]["version"] == ["22.04", "24.04", "26.04"]
    assert {row["target"] for row in jobs["archives"]["strategy"]["matrix"]["include"]} == {
        "x86_64-unknown-linux-gnu", "aarch64-apple-darwin", "x86_64-pc-windows-msvc",
    }


def test_manifest_provenance(tmp_path):
    import os
    import subprocess

    jobs = workflow("native-distribution", ["release/**"])["jobs"]
    target = "x86_64-unknown-linux-gnu"
    dist = tmp_path / "target/distrib"
    dist.mkdir(parents=True)
    (tmp_path / "dist-archive").symlink_to(dist)
    path = dist / f"{target}-dist-manifest.json"
    path.write_text("{}")
    env = dict(os.environ, TARGET=target, EXPECTED_HEAD="123", RUNNER_TEMP=str(tmp_path))
    build, = [s["run"] for s in jobs["archives"]["steps"] if s.get("id") == "distribution-build"]
    stamp = build[build.index('python - "$TARGET"'):build.index('"$dist" build --artifacts global')]
    subprocess.run(["bash", "-ec", stamp], cwd=tmp_path, env=env, check=True)
    for job in ("linux-offline", "combined-installers"):
        run, = [s["run"] for s in jobs[job]["steps"] if "manifest.revision" in s.get("run", "")]
        check = "\n".join(run[run.index('manifest="'):].splitlines()[:3])

        def verify(head):
            return subprocess.run(["bash", "-ec", check], cwd=tmp_path,
                                  env=dict(env, EXPECTED_HEAD=head, source=str(dist), target=target))

        path.write_text("{}")
        assert verify("123").returncode == 0
        assert verify("456").returncode != 0
        path.write_text('{"changed":true}')
        assert verify("123").returncode != 0


def test_generated_blog_repeatability(tmp_path, monkeypatch):
    import shutil

    cli = Path(shutil.which("scriptorium"))
    tool["fixtures"](tmp_path, manifest["seed"])
    directory = tmp_path / "blog"
    path = directory / "out.html"

    def render(seed):
        monkeypatch.setenv("PYTHONHASHSEED", seed)
        monkeypatch.setenv("PYTHONHOME", str(tmp_path / "unrelated"))
        path.unlink(missing_ok=True)
        tool["render_generated"](cli, directory, "post.md", path).check_returncode()
        return tool["measure"](path)

    signature = render("1")
    assert render("2") == signature
    with (directory / "post.md").open("a") as source:
        source.write("\nThe instrument detected a change.\n")
    assert render("2") != signature


@pytest.mark.parametrize("job", ["native-dev", "archives"])
def test_release_job_rejects_pr_only_condition(tmp_path, job):
    source = cases[job]["source"]
    data = yaml.safe_load((ROOT / source).read_text())
    data["jobs"][job]["if"] = "github.event_name == 'pull_request'"
    path = tmp_path / "workflow.yml"
    path.write_text(yaml.safe_dump(data))
    with pytest.raises(ValueError, match=f"job condition changed for {job}"):
        tool["check_workflow"](path, [c for c in cases.values() if c["source"] == source])
