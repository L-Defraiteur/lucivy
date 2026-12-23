#!/bin/bash
# Where a version goes when it is published (23 December 2026): one place for the release jobs and their check.
#
#   release-channel.sh npm-tag <package> <version>   the npm dist-tag: `latest`, or `maintenance-<major>.<minor>` for a
#                                                     version below the published `latest` (a 4.6.x after a 4.7.0)
#   release-channel.sh make-latest <version>         `true` if the version is the highest `v*` tag, else `false`
#
# A version below the published `latest` must never take `latest`: npm refuses to move it down, or moves it. Its tag must
# not read as a SemVer range either — npm refuses `v4.6` (`>=4.6.0 <4.7.0-0`): `maintenance-4.6` does not.
# A registry that does not answer stops the script (code 1); only an unknown package (E404) counts as never
# published. `RELEASE_CHANNEL_LATEST` stands for the published `latest` (the check of ci.yml), `RELEASE_CHANNEL_TAGS` for the
# `v*` tags (one per line).
set -euo pipefail

highest() { printf '%s\n' "$@" | sed 's/^v//' | sort -V | tail -1; }

case "${1:-}" in
  npm-tag)
    name=$2 version=$3
    if [ -n "${RELEASE_CHANNEL_LATEST+set}" ]; then
      latest=$RELEASE_CHANNEL_LATEST
    else
      # Only a package npm does not know (E404) was never published. Any other failure (a registry down, a timeout)
      # stops the publication: an empty answer would give `latest`, and every install would take this version.
      err=$(mktemp)
      if latest=$(npm view "$name" dist-tags.latest 2>"$err"); then
        if [ -z "$latest" ]; then
          # A package npm knows always has a `latest`: an empty answer is a registry that did not say it.
          echo "release-channel: npm gave no published latest for $name; nothing is published" >&2
          rm -f "$err"
          exit 1
        fi
      elif grep -q "code E404" "$err"; then
        latest=""
      else
        echo "release-channel: npm did not say the published latest of $name; nothing is published" >&2
        cat "$err" >&2
        rm -f "$err"
        exit 1
      fi
      rm -f "$err"
    fi
    if [ -n "$latest" ] && [ "$(highest "$latest" "$version")" != "$version" ]; then
      echo "maintenance-$(echo "$version" | cut -d. -f1-2)"
    else
      echo latest
    fi
    ;;
  make-latest)
    version=${2#v}
    tags=${RELEASE_CHANNEL_TAGS-$(git tag -l 'v*')}
    # shellcheck disable=SC2086
    if [ "$(highest $tags "$version")" = "$version" ]; then echo true; else echo false; fi
    ;;
  *)
    echo "usage: release-channel.sh npm-tag <package> <version> | make-latest <version>" >&2
    exit 2
    ;;
esac
