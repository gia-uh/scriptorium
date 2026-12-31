"""Inventory inputs, exercise a candidate or check native documents."""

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
import re
import subprocess
import tempfile
import tomllib

import yaml

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / "tools/qualification.json"
MANIFEST_SHA256 = "943a09432e69f5ed4ef5d400124244478ea816e0863f5431f835ee1664459ac8"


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
    if tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"] != manifest["native_version"]:
        raise ValueError("The native version differs from the release inventory.")
    examples = set(git("ls-files", "examples").splitlines())
    if not examples or any(not (ROOT / path).is_file() for path in examples):
        raise ValueError("The checkout lacks a tracked example.")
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
        "revision": git("rev-parse", "HEAD").strip(), "example_files": examples,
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
                  native_defects=[], executed=[])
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


def validate_output(name, path, seed):

    html = path.suffix == ".html"
    if html:
        text = path.read_text(encoding="utf-8").split("<body", 1)[-1]
        if "</body>" not in text:
            raise ValueError(f"{name} has no HTML body.")
    else:
        from compare_cli import pdf_signature

        signature = pdf_signature(path)
        path.with_name("signature.json").write_text(json.dumps(signature))
        pages = signature["pages"]
        text = "\n".join(page["text"] for page in pages)
        targets = signature["destinations"]
        if not pages or not targets or not signature["outline"]:
            raise ValueError(f"{name} lacks pages or navigation.")
        if any(not isinstance(dest[0], int) or not 0 <= dest[0] < len(pages) for dest in targets.values()):
            raise ValueError(f"{name} has a broken PDF destination.")
    if name == "long-book":
        rng = random.Random(seed)
        expected = [str(rng.randrange(1000)) for _ in range(12600)]
        if re.findall(r"(\d+)\s+pulses", text) != expected:
            raise ValueError("The book lost or reordered sensor values.")
        ids = [f"chap-{n}" for n in range(1, 31)] + [
            "measurements" if n == 1 else f"measurements-{n}" for n in range(1, 31)]
        if html:
            valid = all(text.count(f'id="{key}"') == 1 and f'href="#{key}"' in text for key in ids)
        else:
            links = {dest[0] for page in pages for kind, dest in page["links"] if kind == "/GoTo"}
            valid = all(key in targets and targets[key][0] in links for key in ids)
        if not valid:
            raise ValueError("The book has missing or ambiguous navigation.")
    elif name == "blog":
        if text.count("El café abre al amanecer.") != 2:
            raise ValueError("The blog lost repeated or accented prose.")
    elif name == "paper":
        if "Field observations." not in text or "The mean rate" not in text:
            raise ValueError("The paper lost prose or a bibliography entry.")
        if html and not ('src="figure.svg"' in text and "<svg" in text and 'href="#cite-1"' in text):
            raise ValueError("The paper lost a figure, formula or citation.")
        if not html and ("Figure 1" not in text or "cite-1" not in targets or not pages[0]["links"]):
            raise ValueError("The paper lost its PDF figure or citation link.")


def full(report, output, binary):
    from compare_cli import replay

    public = output / "public"
    public.mkdir()
    with tempfile.TemporaryDirectory() as tmp:
        with tempfile.TemporaryFile() as archive:
            subprocess.run(["git", "archive", "HEAD", "examples"], cwd=ROOT, stdout=archive, check=True)
            archive.seek(0)
            with tarfile.open(fileobj=archive) as source:
                source.extractall(tmp, filter="data")
        data = replay(binary.resolve(), Path(tmp) / "examples", public)
    commands = data["commands"]
    files = data["files"]
    required = {row["id"] for row in report["cases"] if row["id"].endswith(".pdf")}
    required.update(("docs-site/site/search.json", "html-book/web/sw.js", "mymath.py"))
    success = (required <= files.keys() and len(commands) == 16
               and commands[-1].get("drift_untouched")
               and all(c["status"] == c["expected"] for c in commands))
    report["executed"].append(dict(id="public-cli", status=int(not success), commands=len(commands)))
    if not success:
        report["native_defects"].append("public-cli")
    for name, source in [("long-book", "scriptorium.yaml"), ("blog", "post.md"), ("paper", "paper.md")]:
        for extension in ("html", "pdf"):
            case = f"{name}-{extension}"
            directory = output / case
            shutil.copytree(output / "generated" / name, directory)
            path = directory / f"out.{extension}"
            started = time.monotonic()
            result = render_generated(binary.resolve(), directory, source, path)
            (directory / "render.log").write_bytes(result.stdout + result.stderr)
            row = dict(id=case, status=result.returncode, seconds=time.monotonic() - started)
            report["executed"].append(row)
            try:
                result.check_returncode()
                validate_output(name, path, report["seed"])
                row.update(measure(path))
            except (OSError, ValueError, subprocess.CalledProcessError) as error:
                row.update(status=1, error=str(error))
                report["native_defects"].append(case)
            print(row, flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["inventory", "changed", "full"])
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/scriptorium")
    parser.add_argument("--output", type=Path, help="New directory for fixtures and inventory.json")
    parser.add_argument("--require-complete", action="store_true", help="Fail on missing external inputs")
    args = parser.parse_args()
    try:
        manifest = load_manifest(MANIFEST)
        with tempfile.TemporaryDirectory() as tmp:
            output = args.output.resolve() if args.output else Path(tmp)
            if args.output:
                output.mkdir()
            report = inventory(manifest, output)
            if args.command != "inventory":
                started = time.monotonic()
                report["free_bytes"] = shutil.disk_usage(output).free
                changed(report, output, args.binary)
                if args.command == "full":
                    full(report, output, args.binary)
                report["elapsed_seconds"] = time.monotonic() - started
                print("Native defects", report["native_defects"])
            if args.output:
                (output / "inventory.json").write_text(json.dumps(report, indent=2) + "\n")
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        parser.error(str(error))
    for row in report["cases"]:
        size = f"{row['bytes']} bytes" if row["available"] else "pending (external corpus unavailable)"
        print(row["id"], size)
    print(f"{report['available']}/{report['expected']} inputs available, {report['pdfs']} PDFs expected, "
          f"{report['long_book']['words']} generated words. The inventory measures inputs only.")
    return bool(report.get("native_defects")
                or (args.require_complete and report["pending"]))


if __name__ == "__main__":
    raise SystemExit(main())
