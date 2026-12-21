#!/bin/sh
# Select rolling or a version-matched immutable input for native image jobs.
set -eu
version=$(sed -n 's/^VERSION_ID=//p' config/defaults/etc/os-release)
case "$version" in ''|*[!0-9a-z.]*) exit 1 ;; esac
printf '%s\n' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+[a-z]?$'
release=packages
suffix=
if [ "${FROZEN:-}" = true ]; then
    release="v$version"
    test "$GITHUB_REF" = refs/heads/main
    test "$(gh api "repos/$GITHUB_REPOSITORY/commits/$release" --jq .sha)" = "$GITHUB_SHA"
    suffix="-$release"
fi
printf 'version=%s\nrelease=%s\nsuffix=%s\n' "$version" "$release" "$suffix" >>"$GITHUB_OUTPUT"
