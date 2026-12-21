"""Replay public examples with two absolute Scriptorium executables."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from pypdf import PdfReader


def normalized(data, root):
    return data.replace(root.as_uri().encode(), b"file://<root>").replace(
        os.fsencode(root), b"<root>"
    )


def pdf_signature(path):
    reader = PdfReader(path)
    pages = {
        page.indirect_reference.idnum: index
        for index, page in enumerate(reader.pages)
    }

    def destination(value):
        if isinstance(value, list):
            first, *rest = value
            page = pages.get(getattr(first, "idnum", None), str(first))
            return [page, *(str(item) for item in rest)]
        return str(value)

    def links(page):
        for ref in page.get("/Annots", []):
            annotation = ref.get_object()
            if annotation.get("/Subtype") != "/Link":
                continue
            action = annotation.get("/A", {})
            target = annotation.get("/Dest", action.get("/D", action.get("/URI")))
            yield [str(action.get("/S", "/Dest")), destination(target)]

    def outline(items):
        return [
            outline(item) if isinstance(item, list)
            else [item.title, reader.get_destination_page_number(item)]
            for item in items
        ]

    return {
        "pages": [
            {
                "size": list(map(float, page.mediabox)),
                "rotation": page.rotation,
                "text": page.extract_text(),
                "links": list(links(page)),
            }
            for page in reader.pages
        ],
        "destinations": {
            name: destination(dest.dest_array)
            for name, dest in reader.named_destinations.items()
        },
        "outline": outline(reader.outline),
    }


def tree(root):
    files = {}
    for path in sorted(root.rglob("*")):
        name = path.relative_to(root).as_posix()
        if path.is_symlink():
            files[name] = {"link": os.readlink(path)}
        elif path.is_file():
            if path.suffix.lower() == ".pdf":
                files[name] = pdf_signature(path)
            else:
                files[name] = hashlib.sha256(path.read_bytes()).hexdigest()
    return files


def example_commands(root):
    for path in sorted(root.glob("*.md")):
        yield ".", ("render", path.name), 0
    for folder in ("book", "docs-site", "html-book"):
        yield folder, ("render", "scriptorium.yaml"), 0
    for name in ("chapter.md", "math-chapter.md"):
        yield ".", ("tangle", name, "--test"), 0
    yield ".", ("render", "html-book/scriptorium.yaml", "--only", "absent"), 2


def replay(cli, root, evidence):
    env = os.environ.copy()
    for name in ("VIRTUAL_ENV", "CONDA_PREFIX", "PYTHONPATH", "PYTHONHOME", "GIT_DIR", "GIT_WORK_TREE"):
        env.pop(name, None)
    env["PATH"] = os.pathsep.join((str(cli.parent), os.defpath))
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    # The oracle emits CSS variables in Python set order, and docs otherwise
    # derive edit URLs from any unrelated Git repository above the run.
    env["PYTHONHASHSEED"] = "0"
    env["GIT_CEILING_DIRECTORIES"] = str(root.parent)
    records = []

    def run(cwd, args, expected):
        result = subprocess.run(
            [cli, *args], cwd=root / cwd, env=env, capture_output=True,
            timeout=300, check=False,
        )
        prefix = evidence / str(len(records))
        prefix.with_suffix(".stdout").write_bytes(result.stdout)
        prefix.with_suffix(".stderr").write_bytes(result.stderr)
        records.append({
            "cwd": cwd, "args": list(args), "status": result.returncode,
            "expected": expected,
            "stdout": normalized(result.stdout, root).decode("utf-8", "replace"),
            "stderr": normalized(result.stderr, root).decode("utf-8", "replace"),
        })

    for cwd, args, expected in example_commands(root):
        run(cwd, args, expected)
    export = root / "mymath.py"
    if export.is_file():
        original = export.read_bytes()
        drift = original + b"\n# intentional drift\n"
        export.write_bytes(drift)
        run(".", ("tangle", "chapter.md", "--test"), 1)
        records[-1]["drift_untouched"] = export.read_bytes() == drift
        export.write_bytes(original)

    (evidence / "commands.json").write_text(json.dumps(records, indent=2) + "\n")
    files = tree(root)
    (evidence / "tree.json").write_text(json.dumps(files, indent=2) + "\n")
    return {"commands": records, "files": files}


def differences(reference, candidate):
    errors = []
    for label, outcome in (("reference", reference), ("candidate", candidate)):
        for record in outcome["commands"]:
            if record["status"] != record["expected"]:
                errors.append(f"{label}: unexpected exit status for {record['args']}")
            if not record.get("drift_untouched", True):
                errors.append(f"{label}: tangle --test modified the export")
        files = outcome["files"]
        required = {
            "book/book.pdf", "docs-site/sound.pdf", "docs-site/site/search.json",
            "html-book/book-a5.pdf", "html-book/book.pdf", "html-book/web/sw.js",
            "mymath.py",
        }
        for path in sorted(required - files.keys()):
            errors.append(f"{label}: missing {path}")
        if sum(path.endswith(".pdf") for path in files) != 13:
            errors.append(f"{label}: expected 13 PDFs")
    if reference["commands"] != candidate["commands"]:
        errors.append("CLI command observations differ")
    before, after = reference["files"], candidate["files"]
    for path in sorted(before.keys() | after.keys()):
        if path not in before:
            errors.append(f"unexpected file: {path}")
        elif path not in after:
            errors.append(f"missing file: {path}")
        elif before[path] != after[path]:
            errors.append(f"changed file: {path}")
    return errors


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--examples", type=Path, required=True,
                        help="clean examples directory from the reference archive")
    parser.add_argument("--reference", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True,
                        help="parent directory for a new run directory")
    args = parser.parse_args()
    for exe in (args.reference, args.candidate):
        if not exe.is_absolute() or not exe.is_file() or not os.access(exe, os.X_OK):
            parser.error("reference and candidate must be absolute executable paths")
    if not args.examples.is_dir() or any(args.examples.rglob("*.pdf")):
        parser.error("examples must be a clean archive without generated PDFs")
    run = Path(tempfile.mkdtemp(prefix="compat-", dir=args.output)).resolve()
    print(run, flush=True)
    observations = []
    for label, cli in (("reference", args.reference), ("candidate", args.candidate)):
        evidence = run / label
        evidence.mkdir()
        root = evidence / "examples"
        shutil.copytree(args.examples, root)
        observations.append(replay(cli, root, evidence))
    errors = differences(*observations)
    for error in errors:
        print(error)
    print(f"{len(errors)} differences")
    return bool(errors)


if __name__ == "__main__":
    raise SystemExit(main())
