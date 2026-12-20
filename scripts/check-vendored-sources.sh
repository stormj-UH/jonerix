#!/bin/sh
# Verify every remote recipe source has a matching file in sources/.
#
# Match rules intentionally mirror jpkg's JPKG_SOURCE_CACHE lookup:
#   1. exact URL basename
#   2. package-version.*
#   3. package-upstream_version.* where upstream_version strips a trailing -rN
#
# SPDX-License-Identifier: MIT

set -eu

ROOT=${1:-.}
RECIPES=${ROOT}/packages
SOURCES=${ROOT}/sources

failures=0

# When running under a checkout that didn't fetch LFS objects (e.g. the LFS
# bandwidth quota is exhausted, or the runner deliberately skipped `lfs:
# true`), the LFS-tracked source tarballs are present only as small pointer
# files.  Their own sha256 doesn't match the recipe-pinned tarball hash, but
# the pointer's `oid sha256:` line IS the sha256 of the real content.  When
# ALLOW_LFS_POINTER_SOURCES=1, compare that oid with the expected hash
# instead of hashing the file, so a stale or wrong pointer still fails the
# gate. scripts/check-lfs-objects.sh checks that the object itself exists
# on the LFS server.
is_lfs_pointer() {
    lfs_path=$1
    lfs_first=
    IFS= read -r lfs_first < "$lfs_path" || [ -n "$lfs_first" ] || return 1
    [ "$lfs_first" = "version https://git-lfs.github.com/spec/v1" ]
}

lfs_pointer_oid() {
    sed -n 's/^oid sha256:\([0-9a-f]*\)$/\1/p' "$1" | head -n 1
}

# check_lfs_pointer LABEL PATH EXPECTED_SHA256
check_lfs_pointer() {
    oid=$(lfs_pointer_oid "$2")
    if [ -z "$oid" ]; then
        printf 'HASH: %s LFS pointer has no sha256 oid (%s)\n' "$1" "$2" >&2
        failures=$((failures + 1))
    elif [ -z "$3" ]; then
        printf 'LFS: %s is an LFS pointer and has no pinned sha256 (%s)\n' "$1" "$2" >&2
    elif [ "$oid" != "$3" ]; then
        printf 'HASH: %s LFS pointer oid %s does not match expected %s (%s)\n' "$1" "$oid" "$3" "$2" >&2
        failures=$((failures + 1))
    else
        printf 'LFS: %s pointer oid matches the pinned sha256; content not fetched (%s)\n' "$1" "$2" >&2
    fi
}

strip_release_suffix() {
    case "$1" in
        *-r[0-9]*)
            base=${1%-r*}
            suffix=${1##*-r}
            case "$suffix" in
                ''|*[!0-9]*) printf '%s\n' "$1" ;;
                *) printf '%s\n' "$base" ;;
            esac
            ;;
        *) printf '%s\n' "$1" ;;
    esac
}

first_match() {
    pkg=$1
    version=$2
    url=$3

    url_no_query=${url%%\?*}
    url_base=${url_no_query##*/}
    base_version=$(strip_release_suffix "$version")

    if [ -n "$url_base" ] && [ -f "${SOURCES}/${url_base}" ]; then
        printf '%s\n' "${SOURCES}/${url_base}"
        return 0
    fi

    for f in "${SOURCES}/${pkg}-${version}."*; do
        [ -f "$f" ] || continue
        printf '%s\n' "$f"
        return 0
    done

    if [ "$base_version" != "$version" ]; then
        for f in "${SOURCES}/${pkg}-${base_version}."*; do
            [ -f "$f" ] || continue
            printf '%s\n' "$f"
            return 0
        done
    fi

    return 1
}

recipe_value() {
    key=$1
    file=$2
    grep "^${key}[ 	]*=" "$file" 2>/dev/null |
        head -n 1 |
        sed 's/^[^=]*=[ 	]*"//; s/".*$//'
}

check_cached_file() {
    label=$1
    file=$2
    expected=$3
    src=${SOURCES}/${file}

    if [ ! -f "$src" ]; then
        printf 'MISSING: %s vendored file %s\n' "$label" "$file" >&2
        failures=$((failures + 1))
        return
    fi

    if is_lfs_pointer "$src" && [ "${ALLOW_LFS_POINTER_SOURCES:-0}" = 1 ]; then
        check_lfs_pointer "$label" "$src" "$expected"
        return
    fi

    if [ -n "$expected" ]; then
        got=$(sha256sum "$src")
        got=${got%%[ 	]*}
        if [ "$got" != "$expected" ]; then
            printf 'HASH: %s expected %s got %s (%s)\n' "$label" "$expected" "$got" "$src" >&2
            failures=$((failures + 1))
        fi
    fi
}

for recipe in "${RECIPES}"/core/*/recipe.toml \
              "${RECIPES}"/develop/*/recipe.toml \
              "${RECIPES}"/extra/*/recipe.toml; do
    [ -f "$recipe" ] || continue

    pkg=$(recipe_value name "$recipe")
    version=$(recipe_value version "$recipe")
    url=$(recipe_value url "$recipe")
    sha256=$(recipe_value sha256 "$recipe")

    [ -n "$pkg" ] || pkg=$(basename "$(dirname "$recipe")")
    [ -n "$version" ] || version=unknown
    [ -n "$url" ] || continue
    [ "$url" = "local" ] && continue

    if ! src=$(first_match "$pkg" "$version" "$url"); then
        printf 'MISSING: %s %s source for %s\n' "$pkg" "$version" "$url" >&2
        failures=$((failures + 1))
        continue
    fi

    if is_lfs_pointer "$src" && [ "${ALLOW_LFS_POINTER_SOURCES:-0}" = 1 ]; then
        check_lfs_pointer "$pkg" "$src" "$sha256"
        continue
    fi

    if [ -n "$sha256" ]; then
        got=$(sha256sum "$src")
        got=${got%%[ 	]*}
        if [ "$got" != "$sha256" ]; then
            printf 'HASH: %s expected %s got %s (%s)\n' "$pkg" "$sha256" "$got" "$src" >&2
            failures=$((failures + 1))
        fi
    fi
done

# Non-[source] inputs live in build scripts. Read their literal pins without
# executing recipe code. Fail closed if a recipe changes its layout.
build_value() {
    sed -n "s/^${1}=//p" "$2" | tr -d '"'
}

check_pin() {
    case "$2:$3" in
        :*|*/*|*:*[!0-9a-f]*) ;;
        *)
            if [ "${#3}" -eq 64 ]; then
                check_cached_file "$@"
                return
            fi ;;
    esac
    printf 'HASH: missing or invalid pin for %s %s\n' "$1" "$2" >&2
    failures=$((failures + 1))
}

check_pem() {
    check_pin "$1" "$(build_value PEM_NAME "$2")" "$(build_value PEM_SHA256 "$2")"
}
check_pem ca-certificates "$RECIPES/extra/ca-certificates/recipe.toml"
ssl_recipe=$RECIPES/core/libressl/recipe.toml
check_pem libressl "$ssl_recipe"
check_pin libressl-compat "$(build_value OLD_TGZ "$ssl_recipe")" "$(build_value OLD_SHA256 "$ssl_recipe")"
python_recipe=$RECIPES/develop/python3/recipe.toml
pip_wheel=$(build_value PIP_WHL "$python_recipe")
case "$pip_wheel" in
    Lib/ensurepip/_bundled/pip-*.whl)
        # This wheel is inside the verified Python source. Its CA bundle
        # is replaced with the separately vendored PEM during the build.
        check_pem python3 "$python_recipe" ;;
    *) check_pin python3 "$pip_wheel" "$(build_value PIP_WHL_SHA256 "$python_recipe")" ;;
esac
tz_recipe=$RECIPES/core/tzdata/recipe.toml
check_pin tzdata "tzdata$(strip_release_suffix "$(recipe_value version "$tz_recipe")").tar.gz" "$(build_value TZDATA_SHA "$tz_recipe")"

# Match a FILE assignment and its SHA within the same architecture branch.
# Comments between the two are allowed. Never use the next branch's pin.
arch_pin() {
    active=
    while read -r field; do
        case "$field" in
            FILE=*)
                active=
                if [ "$field" = "FILE=\"$2\"" ]; then active=yes; fi ;;
            SHA=*)
                if [ -n "$active" ]; then
                    value=${field#SHA=\"}
                    printf '%s\n' "${value%\"}"
                fi
                active= ;;
        esac
    done < "$1"
}

for tool in go rustup rust; do
    tool_recipe=$RECIPES/develop/$tool/recipe.toml
    tool_version=$(strip_release_suffix "$(recipe_value version "$tool_recipe")")
    for arch in aarch64 x86_64; do
        case "$tool-$arch" in
            go-aarch64) archive="go$tool_version.linux-arm64.tar.gz" ;;
            go-x86_64) archive="go$tool_version.linux-amd64.tar.gz" ;;
            rustup-*) archive="rustup-init-$tool_version-$arch-unknown-linux-musl" ;;
            rust-*) archive="rust-$tool_version-$arch-jonerix-linux-musl.tar.gz" ;;
        esac
        digest=$(arch_pin "$tool_recipe" "$archive")
        check_pin "$tool" "$archive" "$digest"
        if [ "$tool" = rust ]; then
            for part in rustdoc rustfmt; do
                if [ "$(arch_pin "$RECIPES/develop/$part/recipe.toml" "$archive")" != "$digest" ]; then
                    printf 'HASH: %s disagrees with rust for %s\n' "$part" "$archive" >&2
                    failures=$((failures + 1))
                fi
            done
        fi
    done
done
# Pure-Python modules mesa's codegen imports at build time.
check_cached_file mesa mako-1.4.3.tar.gz cd6537fe88d5fec315c55c2f8529bc4ce7a9a352ad7db3eeaa6a66e2dd4ec37a
check_cached_file mesa markupsafe-3.0.3.tar.gz 722695808f4b6457b320fdc131280796bdceb04ab50fe1795cd540799ebe1698
check_cached_file mesa pyyaml-6.0.3.tar.gz d76623373421df22fb4cf8817020cbb7ef15c725b9d5e45f17e189bfc384190f
check_cached_file mesa packaging-26.3.tar.gz 94edc256424af38762eb31306eed28beb9f0efc50a8837492c9d6fd6004aed79

if [ "$failures" -ne 0 ]; then
    printf 'vendored source check failed: %s issue(s)\n' "$failures" >&2
    exit 1
fi

printf 'vendored source check passed\n'
