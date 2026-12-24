#!/bin/bash
# The text of a release page (24 December 2026): the message of its annotated tag, so that the page is whole when the
# release is published, never empty and filled in afterwards.
#
#   release-notes.sh <tag> <file>   writes the message of the annotated tag <tag> to <file>
#
# It refuses (code 1) a lightweight tag, which has no message, and an annotated tag whose message is blank: a release is
# tagged with `git tag -a <tag> -F <notes>`, its notes written before the tag. actions/checkout may fetch a tag as a bare
# commit, without its message: the tag is fetched again by its name first (`RELEASE_NOTES_NO_FETCH=1` skips it, for the
# check of ci.yml, which has no remote).
set -euo pipefail

tag=${1:?usage: release-notes.sh <tag> <file>}
out=${2:?usage: release-notes.sh <tag> <file>}

if [ -z "${RELEASE_NOTES_NO_FETCH:-}" ]; then
  git fetch --force --quiet origin "refs/tags/$tag:refs/tags/$tag"
fi

kind=$(git cat-file -t "refs/tags/$tag" 2>/dev/null || true)
if [ "$kind" != tag ]; then
  echo "release-notes: $tag is not an annotated tag (git cat-file says '${kind:-nothing}'): tag the release with git tag -a $tag -F <notes>" >&2
  exit 1
fi

git for-each-ref --format='%(contents:subject)%0a%0a%(contents:body)' "refs/tags/$tag" > "$out"
if ! grep -q '[^[:space:]]' "$out"; then
  echo "release-notes: the message of $tag is blank: write its notes, then tag again under a new version" >&2
  exit 1
fi
echo "release-notes: $(wc -l < "$out") line(s) from the message of $tag"
