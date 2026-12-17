#!/usr/bin/env bash
# Run the existing examples with the dist candidate outside the checkout.
set -euo pipefail

archive=$(realpath "$1")
evidence=${3:-}
if test -n "$evidence"; then
    mkdir -p "$evidence"
    evidence=$(realpath "$evidence")
fi
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
tar -xzf "$archive" -C "$out"
binary=$(find "$out" -type f -name scriptorium -print -quit)
test -n "$binary"
export PATH="$(dirname "$binary"):$PATH"
test "$(command -v scriptorium)" = "$binary"
scriptorium --version
digest=$(sha256sum < "$binary")
printf '%s\n' "${digest%% *}  scriptorium"
oracle=62dd0e788cf2625c1c995dc0979b5f0cc644267e
git archive "$oracle" examples | tar -xf - -C "$out"
if test "${2:-}" = --migrate; then
    mkdir "$out/oracle"
    git archive "$oracle" | tar -xf - -C "$out/oracle"
    uv sync --locked --project "$out/oracle"
    cp "$out/examples/note.md" "$out/migration.md"
    legacy="$out/oracle/.venv/bin/scriptorium"
    before=$(sha256sum "$legacy")
    (
        cd "$out"
        source "$out/oracle/.venv/bin/activate"
        test "$(command -v scriptorium)" = "$legacy"
        python -c 'from importlib.metadata import version; assert version("scriptorium") == "0.14.0"; print("scriptorium", version("scriptorium"))'
        scriptorium render migration.md --no-execute -o legacy.pdf
        export PATH="$(dirname "$binary"):$PATH"
        hash -r
        test "$(command -v scriptorium)" = "$binary"
        scriptorium render migration.md --no-execute -o native.pdf
        test "$(sha256sum "$legacy")" = "$before"
        export PATH="$out/oracle/.venv/bin:$PATH"
        hash -r
        test "$(command -v scriptorium)" = "$legacy"
        pdfinfo legacy.pdf >/dev/null
        pdfinfo native.pdf >/dev/null
        sha256sum migration.md legacy.pdf native.pdf
    )
fi
cd "$out/examples"
for doc in *.md; do
    scriptorium render "$doc"
    test -s "${doc%.md}.pdf"
done
for project in book docs-site html-book; do
    (cd "$project" && scriptorium render scriptorium.yaml)
done
for pdf in *.pdf */*.pdf; do
    pdfinfo "$pdf" >/dev/null
done
test -s book/book.pdf
test -s docs-site/sound.pdf
test -s docs-site/site/search.json
test -s html-book/book-a5.pdf
test -s html-book/book.pdf
test -s html-book/web/sw.js
test "$(pdfinfo deck.pdf | awk '/^Pages:/ {print $2}')" -eq 12
test "$(pdfinfo speaker.pdf | awk '/^Pages:/ {print $2}')" -eq 4
pdffonts math-chapter.pdf
scriptorium tangle chapter.md --test
scriptorium tangle math-chapter.md --test
printf '\n# intentional drift\n' >> mymath.py
cp mymath.py changed
rc=0
scriptorium tangle chapter.md --test || rc=$?
test "$rc" -eq 1
cmp mymath.py changed
rc=0
scriptorium render html-book/scriptorium.yaml --only absent || rc=$?
test "$rc" -eq 2
count=$(find . -name '*.pdf' | wc -l)
test "$count" -eq 13
find . -name '*.pdf' -print0 | sort -z | xargs -0 sha256sum
if test -n "$evidence"; then
    while IFS= read -r -d '' pdf; do
        mkdir -p "$evidence/$(dirname "$pdf")"
        cp "$pdf" "$evidence/$pdf"
    done < <(find . -type f -name '*.pdf' -print0)
    if test "${2:-}" = --migrate; then
        (
            cd "$out"
            sha256sum migration.md legacy.pdf native.pdf
        ) > "$evidence/migration.sha256"
    fi
    printf '%s\n' "${digest%% *}  scriptorium" > "$evidence/candidate.sha256"
fi
printf '%s PDFs\n' "$count"
