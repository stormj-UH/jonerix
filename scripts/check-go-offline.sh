#!/bin/sh
# Verify Go package builds are locked to vendored module inputs.
#
# SPDX-License-Identifier: MIT

set -eu

ROOT=${1:-.}
RECIPES=${ROOT}/packages
SOURCES=${ROOT}/sources

failures=0

fail() {
    printf '%s\n' "$*" >&2
    failures=$((failures + 1))
}

check_go_flags() {
    recipe=$1

    grep -n 'go ' "$recipe" 2>/dev/null | while IFS= read -r row; do
        line=${row%%:*}
        text=${row#*:}
        trimmed=$(printf '%s\n' "$text" | sed 's/^[	 ]*//')

        case "$trimmed" in
            \#*|echo\ *|printf\ *) continue ;;
        esac

        with_prefix=" $text"

        case "$with_prefix" in
            *[!A-Za-z0-9_]go\ mod\ download*|*[!A-Za-z0-9_]go\ get\ *|*[!A-Za-z0-9_]go\ install\ *)
                printf 'GO: %s:%s uses network-prone command: %s\n' "$recipe" "$line" "$text" >&2
                exit 2
                ;;
            *[!A-Za-z0-9_]go\ build*|*[!A-Za-z0-9_]go\ test*)
                case "$text" in
                    *'-mod=vendor'*) ;;
                    *)
                        printf 'GO: %s:%s missing -mod=vendor: %s\n' "$recipe" "$line" "$text" >&2
                        exit 2
                        ;;
                esac
                ;;
        esac
    done
}

# Resolve the same cache names as jpkg build. GitHub tag URLs are
# frequently renamed to <package>-<version>.tar.* in sources/.
recipe_value() {
    sed -n "s/^$1[[:space:]]*=[[:space:]]*\"\([^\"]*\)\".*/\1/p" "$2" | head -n 1
}

check_vendor_tarball() {
    label=$(recipe_value name "$1")
    version=$(recipe_value version "$1")
    url=$(recipe_value url "$1")
    if [ -z "$label" ] || [ -z "$version" ] || [ -z "$url" ]; then
        fail "GO: missing name, version or source URL in $1"
        return
    fi
    upstream=$(printf '%s\n' "$version" | sed 's/-r[0-9][0-9]*$//')
    for src in "$SOURCES/${url##*/}" "$SOURCES/$label-$version."* "$SOURCES/$label-$upstream."*; do
        [ -f "$src" ] || continue
        if ! tar tf "$src" >"$listing" 2>/dev/null; then
            fail "GO: unreadable source archive for $label: $src"
            return
        fi
        if ! grep -Eq '(^|/)go\.mod$' "$listing"; then
            fail "GO: $label tarball has no go.mod: $src"
        fi
        if ! grep -Eq '(^|/)vendor/modules\.txt$' "$listing"; then
            fail "GO: $label tarball has no vendor/modules.txt: $src"
        fi
        return
    done
    fail "GO: missing vendored tarball for $label $version"
}

listing=$(mktemp)
trap 'rm -f "$listing"' EXIT
trap 'exit 1' HUP INT TERM

for recipe in "${RECIPES}"/core/*/recipe.toml \
              "${RECIPES}"/develop/*/recipe.toml \
              "${RECIPES}"/extra/*/recipe.toml; do
    [ -f "$recipe" ] || continue
    if ! check_go_flags "$recipe"; then
        failures=$((failures + 1))
    fi
    if grep -Eq '^build[[:space:]]*=[[:space:]]*\[.*"go"' "$recipe"; then
        check_vendor_tarball "$recipe"
    fi
done

if [ "$failures" -ne 0 ]; then
    printf 'go offline check failed: %s issue(s)\n' "$failures" >&2
    exit 1
fi

printf 'go offline check passed\n'
