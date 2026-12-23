#!/bin/bash
# Where a version goes when it is published (23 December 2026): one place for the release jobs and their check.
#
#   release-channel.sh npm-tag <package> <version>   the npm dist-tag: `latest`, or `maintenance-<major>.<minor>` for a
#                                                     version below the published `latest` (a 4.6.x after a 4.7.0)
#   release-channel.sh make-latest <version>         `true` if the version is the highest `v*` tag, else `false`
#
# A version below the published `latest` must never take `latest`: npm refuses to move it down, or moves it. Its tag must
# not read as a SemVer range either — npm refuses `v4.6` (`>=4.6.0 <4.7.0-0`): `maintenance-4.6` does not.
# `RELEASE_CHANNEL_LATEST` stands for the published `latest` (the check of ci.yml), `RELEASE_CHANNEL_TAGS` for the
# `v*` tags (one per line).
set -euo pipefail

highest() { printf '%s\n' "$@" | sed 's/^v//' | sort -V | tail -1; }

case "${1:-}" in
  npm-tag)
    name=$2 version=$3
    latest=${RELEASE_CHANNEL_LATEST-$(npm view "$name" dist-tags.latest 2>/dev/null || true)}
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
