#!/bin/bash
# Whether a push or a pull request changes texts only (24 December 2026, Lucie: "the md must no longer change anything,
# no longer rerun jobs"). Prints `true` when every changed file is a text, `false` otherwise; ci.yml skips its jobs on
# `true` (a skipped job counts as passed for the branch protection), build.yml has its own `paths-ignore`.
#
#   ONLY_TEXTS_REF=<github.ref> ONLY_TEXTS_BASE=<sha> ONLY_TEXTS_HEAD=<sha> only-texts.sh
#
# A text is a `*.md` file or anything under `docs/`, except a file the code reads: a `.md` path written in a Rust file
# (an `include_str!`, a `read_to_string`, a `concat!` of the manifest's directory; leading `/` and `../` dropped): any
# change to it is code, by its exact name, read from the head's own tree. A `readme = "…"` of a Cargo.toml or
# pyproject.toml only has to exist (`cargo package`, the wheel): rewriting it is a text, deleting or renaming it is code.
#
# In doubt, it says `false`: a tag (a release always runs everything), a base that is empty, all zeros (the first push
# of a branch) or not in the history, a diff that fails or is empty. For a pull request the diff is taken from the merge
# base, so that what main gained since the branch left it is not counted.
set -uo pipefail

ref=${ONLY_TEXTS_REF:-}
base=${ONLY_TEXTS_BASE:-}
head=${ONLY_TEXTS_HEAD:-HEAD}

code() { echo "only-texts: code ($1)" >&2; echo false; exit 0; }

case "$ref" in refs/tags/*) code "a tag runs everything" ;; esac
[ -n "$base" ] || code "no base"
[ -n "${base//0/}" ] || code "the first push of a branch"
git cat-file -e "$base^{commit}" 2>/dev/null || code "the base $base is not in the history"
git cat-file -e "$head^{commit}" 2>/dev/null || code "the head $head is not in the history"

from=$(git merge-base "$base" "$head" 2>/dev/null) || code "no merge base"
changed=$(git diff --name-status "$from" "$head" 2>/dev/null) || code "the diff failed"
[ -n "$changed" ] || code "an empty diff"

# The texts the code reads, as the head names them: any change to one of them is code.
read_by_code=$(
  git grep -h -oE '"[^"]*\.md"' "$head" -- '*.rs' 2>/dev/null \
    | tr -d '"' | sed -E 's#^/+##; s#^(\.\./)+##' | sort -u
)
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
