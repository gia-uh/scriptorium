"""Inventory native qualification inputs without executing the release matrix."""

import argparse
import hashlib
import json
from pathlib import Path
import random
import subprocess
import tempfile
import tomllib

import yaml

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / "tools/qualification.json"
MANIFEST_SHA256 = "63b2edeff0c518d7764223ae33d017e99364b4823f786ad52aae1cec18a48a15"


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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["inventory"])
    parser.add_argument("--output", type=Path, help="New directory for fixtures and inventory.json")
    parser.add_argument("--require-complete", action="store_true", help="Fail on missing external inputs")
    args = parser.parse_args()
    try:
        manifest = load_manifest(MANIFEST)
        with tempfile.TemporaryDirectory() as tmp:
            output = args.output or Path(tmp)
            if args.output:
                output.mkdir()
            report = inventory(manifest, output)
            if args.output:
                (output / "inventory.json").write_text(json.dumps(report, indent=2) + "\n")
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        parser.error(str(error))
    for row in report["cases"]:
        size = f"{row['bytes']} bytes" if row["available"] else "pending (external corpus unavailable)"
        print(row["id"], size)
    print(f"{report['available']}/{report['expected']} inputs available, {report['pdfs']} PDFs expected, "
          f"{report['long_book']['words']} generated words. Qualification remains unverified.")
    return bool(args.require_complete and report["pending"])


if __name__ == "__main__":
    raise SystemExit(main())
