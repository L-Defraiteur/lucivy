#!/bin/bash
# Whether a push or a pull request changes texts only (24 December 2026, Lucie: "the md must no longer change anything,
# no longer rerun jobs"). Prints `true` when every changed file is a text, `false` otherwise; ci.yml skips its jobs on
# `true` (a skipped job counts as passed for the branch protection); build.yml has its own `paths` filter.
#
#   ONLY_TEXTS_EVENT=<github.event_name> ONLY_TEXTS_REF=<github.ref> ONLY_TEXTS_BASE=<sha> ONLY_TEXTS_HEAD=<sha> only-texts.sh
#
# A text is a `*.md` file or anything under `docs/`, except a file the code reads: a `.md` path written in a Rust file
# (an `include_str!`, a `read_to_string`, a `concat!` of the manifest's directory; leading `/` and `../` dropped): any
# change to it is code, by its exact name, read from the head's own tree. A `readme = "…"` of a Cargo.toml or
# pyproject.toml only has to exist (`cargo package`, the wheel): rewriting it is a text, deleting or renaming it is code.
#
# In doubt, it says `false`: a tag (a release always runs everything), a push outside main, a base that is empty, all zeros (the first push
# of a branch) or not in the history, a diff that fails or is empty. For a pull request the diff is taken from the merge
# base, so that what main gained since the branch left it is not counted.
set -uo pipefail

ref=${ONLY_TEXTS_REF:-}
base=${ONLY_TEXTS_BASE:-}
head=${ONLY_TEXTS_HEAD:-HEAD}

code() { echo "only-texts: code ($1)" >&2; echo false; exit 0; }

case "$ref" in refs/tags/*) code "a tag runs everything" ;; esac
# A push outside main compares only the last push (`github.event.before`): code pushed, then a text a minute later,
# and the CI of the code cancelled by the concurrency, would say texts and show green without the code having run.
# main only takes fast-forward merges of pull requests, whose whole diff was compared; a pull request compares its
# whole diff from the merge base.
if [ "${ONLY_TEXTS_EVENT:-}" = push ] && [ "$ref" != refs/heads/main ]; then code "a push outside main"; fi
[ -n "$base" ] || code "no base"
[ -n "${base//0/}" ] || code "the first push of a branch"
git cat-file -e "$base^{commit}" 2>/dev/null || code "the base $base is not in the history"
git cat-file -e "$head^{commit}" 2>/dev/null || code "the head $head is not in the history"

from=$(git merge-base "$base" "$head" 2>/dev/null) || code "no merge base"
changed=$(git diff --name-status "$from" "$head" 2>/dev/null) || code "the diff failed"
[ -n "$changed" ] || code "an empty diff"

# The texts the code reads, as the head names them: any change to one of them is code.
# Each path is taken three ways: resolved from the directory of the file that writes it (`include_str!("../README.md")`
# in `luciole/src` is `luciole/README.md`); for a path that starts with `/` (a `concat!` of the manifest's directory),
# from the directory of the nearest Cargo.toml; and with its leading `/` and `../` dropped (`"/../docs/…"`). A path is a
# `.md` anywhere, or any file under `docs/`. If this list cannot be made whole, it says code: `git grep` may only
# answer "nothing found" (1), and the reader must end well.
literals=$(git grep -o -E '"[^"]*(\.md|docs/[^"]+)"' "$head" -- '*.rs' 2>/dev/null); rc=$?
[ $rc -le 1 ] || code "the list of texts the code reads failed (git grep $rc)"
manifests=$(git ls-tree -r --name-only "$head" 2>/dev/null | grep -E '(^|/)Cargo\.toml$') || code "no Cargo.toml in the head"
read_by_code=$(MANIFESTS=$manifests python3 -c '
import os, sys
crates = sorted({os.path.dirname(m) for m in os.environ["MANIFESTS"].split("\n") if m}, key=len, reverse=True)
for raw in sys.stdin.buffer:
    line = raw.decode("utf-8", errors="surrogateescape").rstrip("\n")
    if not line:
        continue
    _, path, lit = line.split(":", 2)
    lit = lit.strip("\"")
    print(os.path.normpath(os.path.join(os.path.dirname(path), lit)))
    if lit.startswith("/"):
        crate = next((c for c in crates if c == "" or path.startswith(c + "/")), "")
        print(os.path.normpath(os.path.join(crate, lit.lstrip("/"))))
    stripped = lit.lstrip("/")
    while stripped.startswith("../"):
        stripped = stripped[3:]
    print(stripped)
' <<< "$literals") || code "the list of texts the code reads failed (its reader stopped)"
read_by_code=$(printf '%s\n' "$read_by_code" | sort -u)
# The readmes the packages declare, as the base names them: `cargo package` and the wheel only need them to exist, so
# rewriting one is a text, and deleting or renaming one is code.
declared_readmes=$(
  git grep -n -E '^[[:space:]]*readme[[:space:]]*=[[:space:]]*"[^"]+"' "$from" -- '*Cargo.toml' '*pyproject.toml' 2>/dev/null \
    | while IFS= read -r line; do
        file=${line#*:}; file=${file%%:*}
        name=$(printf '%s\n' "$line" | grep -oE '"[^"]+"' | head -1 | tr -d '"')
        dir=$(dirname "$file"); [ "$dir" = . ] && echo "$name" || echo "$dir/$name"
      done
)

while IFS=$'\t' read -r status path rest; do
  for p in "$path" ${rest:+"$rest"}; do
    case "$p" in
      *.md|docs/*) ;;
      *) code "$p is not a text" ;;
    esac
    # A text the code reads, by its exact name.
    if printf '%s\n' "$read_by_code" | grep -qxF -- "$p"; then code "$p is read by the code"; fi
  done
  case "$status" in
    M) ;;
    *) if printf '%s\n' "$declared_readmes" | grep -qxF -- "$path"; then code "$path, a declared readme, is $status"; fi ;;
  esac
done <<< "$changed"

echo "only-texts: texts only ($(printf '%s\n' "$changed" | wc -l) file(s))" >&2
echo true
