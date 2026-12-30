"""Inventory inputs, exercise a candidate or verify published archives."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import sys
import tarfile
import time
import random
import subprocess
import tempfile
import tomllib

import yaml

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / "tools/qualification.json"
MANIFEST_SHA256 = "c999c851b1584cda5f9a441633ea3878fc715c10304930eb6c70d052add30a9d"


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT, text=True)


def load_manifest(path):
    data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != MANIFEST_SHA256:
        raise ValueError("The case manifest differs from the reviewed SHA-256.")
    return json.loads(data)


def fixtures(root, seed):
    rng = random.Random(seed)
    book = root / "long-book"
    book.mkdir(parents=True)
    names = [f"chapter-{i:02}.md" for i in range(1, 31)]
    (book / "scriptorium.yaml").write_text(
        f'theme: book\nvars: {{title: "Field notes"}}\nfiles: {json.dumps(names)}\n',
        encoding="utf-8",
    )
    words = 0
    for i, name in enumerate(names, 1):
        paragraphs = ["::: toc\n:::"] if i == 1 else []
        paragraphs.append(f"# Observations {{#chap-{i}}}")
        paragraphs.append("## Measurements")
        paragraphs.append("The café opens before sunrise.")
        if i in (1, 15, 30):
            paragraphs.append("We compare @chap-1, @chap-15 and @chap-30.")
        for _ in range(60):
            samples = [
                f"The sensor recorded {rng.randrange(1000)} pulses during the observation period."
                for _ in range(7)
            ]
            text = " ".join(samples)
            words += len(text.split())
            paragraphs.append(text)
        (book / name).write_text("\n\n".join(paragraphs) + "\n", encoding="utf-8")

    blog = root / "blog"
    blog.mkdir()
    (blog / "post.md").write_text(
        "---\ntheme: note\nlang: es\ntitle: La mañana\n---\n\n# La mañana\n\n"
        "El café abre al amanecer.\n\nEl café abre al amanecer.\n", encoding="utf-8",
    )
    paper = root / "paper"
    paper.mkdir()
    (paper / "figure.svg").write_bytes((ROOT / "examples/assets/figure1.svg").read_bytes())
    (paper / "paper.md").write_text(
        "---\ntheme: article\ntitle: Pulse counts\nbibliography:\n"
        "  log: Field observations.\n---\n\n# Results\n\n"
        "The mean rate is $r=n/t$ [@log].\n\n![Counts](figure.svg)\n\n"
        "::: references\n:::\n", encoding="utf-8",
    )
    return {"chapters": len(names), "words": words}


def check_workflow(path, cases):
    try:
        workflow = yaml.load(path.read_text(), Loader=yaml.BaseLoader)
    except yaml.YAMLError as error:
        raise ValueError(f"Invalid workflow {path}: {error}") from error
    jobs = (workflow or {}).get("jobs", {})
    if set(jobs) != {case["id"] for case in cases}:
        raise ValueError(f"Qualification jobs changed in {path}")
    for case in cases:
        name = case["id"]
        job = jobs[name]
        expected_if = "always()" if name in {"linux-offline", "combined-installers"} else None
        if job.get("if") != expected_if:
            raise ValueError(f"Qualification job condition changed for {name}")
        matrix = job.get("strategy", {}).get("matrix")
        if matrix != case.get("matrix") or job.get("runs-on") != case["runs-on"]:
            raise ValueError(f"Qualification matrix changed for {name}")
        steps = job.get("steps", [])
        if name == "test" and not any(
            step.get("with", {}).get("python-version") == "${{ matrix.python }}" for step in steps
        ):
            raise ValueError("The test job must use the Python matrix.")
        commands = set()
        for step in steps:
            # Join shell continuations before matching complete invocations.
            script = step.get("run", "").replace("\\\n", " ")
            for line in script.splitlines():
                commands.add((step.get("if"), " ".join(line.split())))
        for required in case["commands"]:
            if (required.get("if"), required["run"]) not in commands:
                raise ValueError(f"Missing qualification command in {name}: {required['run']}")


def check_sources(manifest):
    base, oracle = manifest["baseline"], manifest["oracle"]
    native = tomllib.loads(git("show", f"{base}:Cargo.toml"))["workspace"]["package"]
    python = tomllib.loads(git("show", f"{oracle}:pyproject.toml"))["project"]
    if (native["version"], python["version"]) != (manifest["native_version"], manifest["oracle_version"]):
        raise ValueError("The pinned versions disagree with the source archives.")

    paths = ["examples", "tools/compare_cli.py", "tests", "crates/scriptorium/tests",
             "crates/scriptorium-core/tests", "crates/scriptorium-pdf/tests"]
    expected = set(git("ls-tree", "-r", "--name-only", base, *paths).splitlines())
    missing = sorted(path for path in expected if not (ROOT / path).is_file())
    if missing:
        raise ValueError(f"Missing matrix inputs: {missing}")
    # The standalone consumer was added after the Python oracle.
    examples = set(git("ls-tree", "-r", "--name-only", oracle, "examples").splitlines())
    tracked = set(git("ls-files", "examples").splitlines())
    public = {p for p in tracked if not p.startswith("examples/pdf-consumer/")}
    if public != examples:
        raise ValueError(f"Example roster changed: {sorted(public ^ examples)}")
    fixed = ["tools/compare_cli.py", "crates/scriptorium-core/tests/compare.py",
             "crates/scriptorium-core/tests/fixtures", "crates/scriptorium/tests/freeze_compat.py"]
    changed = git("diff", "--name-only", base, "--", *fixed)
    changed += git("diff", "--name-only", oracle, "--", *sorted(examples))
    if changed:
        raise ValueError(f"Matrix sources changed: {changed}")
    workflows = {}
    for case in manifest["cases"]:
        if "commands" in case:
            workflows.setdefault(case["source"], []).append(case)
    for source, cases in workflows.items():
        check_workflow(ROOT / source, cases)
    return len(examples)


def measure(path):
    files = [path] if path.is_file() else sorted(p for p in path.rglob("*") if p.is_file())
    digest = hashlib.sha256()
    size = 0
    for file in files:
        data = file.read_bytes()
        size += len(data)
        digest.update(file.relative_to(path.parent).as_posix().encode() + b"\0")
        digest.update(hashlib.sha256(data).digest())
    if not size:
        raise ValueError(f"Missing or empty case input: {path}")
    return {"bytes": size, "sha256": digest.hexdigest()}


def inventory(manifest, output):
    examples = check_sources(manifest)
    generated = output / "generated"
    counts = fixtures(generated, manifest["seed"])
    limits = manifest["budgets"]
    cases = manifest["cases"]
    pdfs = sum(c["id"].endswith(".pdf") for c in cases)
    if (counts["words"] < limits["min_words"] or counts["chapters"] < limits["min_chapters"]
            or pdfs != limits["pdf_count"] or limits["unresolved"] != 0):
        raise ValueError("The inventory violates the S09 budgets.")
    pending = []
    rows = []
    for case in cases:
        source = case["source"]
        if source is None:
            pending.append(case["id"])
            rows.append({**case, "available": False, "bytes": None})
            continue
        path = (output if source.startswith("generated/") else ROOT) / source
        observed = measure(path)
        if "input_sha256" in case and case["input_sha256"] != observed["sha256"]:
            raise ValueError(f"Generated input changed: {source}")
        rows.append({**case, "available": True, **observed})
    return {
        **manifest, "cases": rows, "manifest_sha256": MANIFEST_SHA256,
        "revision": git("rev-parse", "HEAD").strip(), "oracle_files": examples,
        "long_book": counts, "pdfs": pdfs, "expected": len(rows),
        "available": len(rows) - len(pending), "pending": pending,
        "qualification": "unverified",
    }


def changed(report, output, binary):
    binary = binary.resolve(strict=True)
    version = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    actual = subprocess.check_output([binary, "--version"], text=True).strip()
    if actual != f"scriptorium {version}":
        raise ValueError(f"Unexpected candidate {actual}")
    with binary.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    report.update(candidate=dict(version=version, sha256=digest, system=platform.platform()),
                  native_defects=[], oracle_only=[], executed=[], differences=[])
    print(report["revision"], report["candidate"], flush=True)
    for name in ("source-map", "frozen-release"):
        command = [sys.executable, str(ROOT / f"crates/scriptorium/tests/{name}.py"), str(binary)]
        result = subprocess.run(command, capture_output=True, timeout=300)
        (output / (name + ".log")).write_bytes(result.stdout + result.stderr)
        print((result.stdout + result.stderr).decode(errors="replace"), flush=True)
        if result.returncode:
            report["native_defects"].append(name)
        report["executed"].append(dict(id=name, command=command, status=result.returncode))


def render_generated(cli, directory, source, path):
    # Match the pinned compare_cli.replay environment, including CSS set order.
    env = os.environ.copy()
    for name in ("VIRTUAL_ENV", "CONDA_PREFIX", "PYTHONPATH", "PYTHONHOME", "GIT_DIR", "GIT_WORK_TREE"):
        env.pop(name, None)
    env.update(PATH=os.pathsep.join((str(cli.parent), os.defpath)),
               PYTHONDONTWRITEBYTECODE="1", PYTHONHASHSEED="0",
               GIT_CEILING_DIRECTORIES=str(directory.parent))
    args = [cli, "render", source, "--no-execute", "-o", path]
    if path.suffix == ".html":
        args.append("--html")
    return subprocess.run(args, cwd=directory, env=env, capture_output=True, timeout=1800)


def full(report, output, binary):
    from compare_cli import pdf_signature

    oracle = output / "oracle"
    oracle.mkdir()
    with tempfile.TemporaryFile() as archive:
        subprocess.run(["git", "archive", report["oracle"]], cwd=ROOT, stdout=archive, check=True)
        archive.seek(0)
        with tarfile.open(fileobj=archive) as source:
            source.extractall(oracle, filter="data")
    subprocess.run(["uv", "sync", "--locked", "--project", oracle], check=True)
    reference = oracle / ".venv/bin/scriptorium"
    binary = binary.resolve()
    command = [sys.executable, ROOT / "tools/compare_cli.py", "--examples", oracle / "examples",
               "--reference", reference, "--candidate", binary, "--output", output]
    replay = subprocess.run(command, capture_output=True, text=True, timeout=7200)
    (output / "comparison.log").write_text(replay.stdout + replay.stderr)
    report["executed"].append(dict(id="public-cli", status=replay.returncode))
    if replay.returncode:
        report["differences"].append("public-cli")
    for line in replay.stdout.splitlines():
        if line.startswith("reference:"):
            report["oracle_only"].append(line)
        elif line.startswith("candidate:"):
            report["native_defects"].append(line)
    for name, source in [("long-book", "scriptorium.yaml"), ("blog", "post.md"), ("paper", "paper.md")]:
        for extension in ("html", "pdf"):
            case = f"{name}-{extension}"
            signatures = []
            for side, cli in [("reference", reference), ("candidate", binary)]:
                directory = output / case / side
                shutil.copytree(output / "generated" / name, directory)
                path = directory / f"out.{extension}"
                started = time.monotonic()
                result = render_generated(cli, directory, source, path)
                (directory / "render.log").write_bytes(result.stdout + result.stderr)
                report["executed"].append(dict(id=case, side=side, status=result.returncode,
                                               seconds=time.monotonic() - started))
                if result.returncode or not path.is_file() or not path.stat().st_size:
                    report["oracle_only" if side == "reference" else "native_defects"].append(case)
                    continue
                signature = pdf_signature(path) if extension == "pdf" else measure(path)
                (directory / "signature.json").write_text(json.dumps(signature))
                signatures.append(signature)
            if len(signatures) != 2 or signatures[0] != signatures[1]:
                report["differences"].append(case)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["inventory", "changed", "full", "published"])
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/scriptorium")
    parser.add_argument("--tag")
    parser.add_argument("--drills", type=Path, help="Directory with signed production drill evidence")
    parser.add_argument("--output", type=Path, help="New directory for fixtures and inventory.json")
    parser.add_argument("--require-complete", action="store_true", help="Fail on missing external inputs")
    args = parser.parse_args()
    try:
        manifest = load_manifest(MANIFEST)
        with tempfile.TemporaryDirectory() as tmp:
            output = args.output.resolve() if args.output else Path(tmp)
            if args.output:
                output.mkdir()
            if args.command == "published":
                from native_release import published
                if not args.drills or not args.output:
                    parser.error("The published check requires --drills and --output.")
                published(args.tag, output, args.drills)
                return False
            report = inventory(manifest, output)
            if args.command != "inventory":
                started = time.monotonic()
                report["free_bytes"] = shutil.disk_usage(output).free
                changed(report, output, args.binary)
                if args.command == "full":
                    full(report, output, args.binary)
                report["elapsed_seconds"] = time.monotonic() - started
                ran = {entry["id"] for entry in report["executed"]}
                if args.command == "full":
                    ran.update(("long-book", "paper", "blog"))
                    if not next(r for r in report["executed"] if r["id"] == "public-cli")["status"]:
                        ran.update(c["id"] for c in report["cases"] if c["source"] and c["source"].startswith("examples/"))
                report["pending"] = [c["id"] for c in report["cases"] if c["id"] not in ran]
                for field in ("native_defects", "oracle_only", "accepted_differences", "differences", "pending"):
                    print(field, report[field])
            if args.output:
                (output / "inventory.json").write_text(json.dumps(report, indent=2) + "\n")
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        parser.error(str(error))
    for row in report["cases"]:
        size = f"{row['bytes']} bytes" if row["available"] else "pending (external corpus unavailable)"
        print(row["id"], size)
    print(f"{report['available']}/{report['expected']} inputs available, {report['pdfs']} PDFs expected, "
          f"{report['long_book']['words']} generated words. Qualification remains unverified.")
    return bool(report.get("native_defects") or report.get("differences") or report.get("oracle_only")
                or (args.require_complete and report["pending"]))


if __name__ == "__main__":
    raise SystemExit(main())
