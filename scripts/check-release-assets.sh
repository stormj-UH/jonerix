#!/bin/sh
# check-release-assets.sh — compare the files on a package release with its INDEX.
#
# check-index-drift.sh compares the INDEX with the recipes. This script
# covers the other side: what is actually downloadable. It reports
#
#   ERROR   stray       a .jpkg on the release that the INDEX does not list
#                       (an upload that never went through the INDEX and its
#                       signature, or a superseded build that was not removed)
#   ERROR   missing     an INDEX entry whose .jpkg is not on the release
#   ERROR   size        the release file's size differs from the INDEX entry
#   ERROR   incomplete  an asset whose upload never finished (state is not
#                       "uploaded"): listed with a size, but a download gets
#                       404. It counts as absent, so its INDEX entry is also
#                       reported as missing
#   ERROR   stray-sig   a detached <file>.jpkg.sig without its .jpkg
#   ERROR   no-sig      the release has no INDEX.zst.sig (package signatures
#                       are inside each .jpkg and are checked by jpkg itself)
#   WARN    old         with SINCE=<ISO date>: a listed .jpkg uploaded before it
#                       (for a release in which every package is rebuilt)
#
# Exit status: 0 clean, 1 findings (WARN only with STRICT=1), 2 usage or
# fetch errors.
#
# Usage:
#   scripts/check-release-assets.sh                 # the rolling `packages` release
#   TAG=v1.2.5 scripts/check-release-assets.sh
#   SINCE=2026-12-18T00:00:00Z STRICT=1 scripts/check-release-assets.sh
#
# Environment: REPO (default stormj-UH/jonerix), TAG (default packages),
# SINCE, STRICT. Needs gh (authenticated), zstd, awk, sort.
#
# SPDX-License-Identifier: 0BSD

set -eu
# comm, join and sort must agree on one collation.
LC_ALL=C
export LC_ALL

REPO="${REPO:-stormj-UH/jonerix}"
TAG="${TAG:-packages}"
SINCE="${SINCE:-}"
STRICT="${STRICT:-0}"

W=$(mktemp -d)
trap 'rm -rf "$W"' EXIT INT TERM

fetch_error() {
    echo "$1" >&2
    exit 2
}

# name<TAB>size<TAB>uploaded<TAB>state, one line per asset (paginated: the
# release holds several hundred files).
rel_id=$(gh api "repos/$REPO/releases/tags/$TAG" --jq .id 2>/dev/null) ||
    fetch_error "cannot read release $TAG of $REPO"
[ -n "$rel_id" ] || fetch_error "cannot read release $TAG of $REPO"
gh api --paginate "repos/$REPO/releases/$rel_id/assets?per_page=100" \
    --jq '.[] | [.name, (.size|tostring), .updated_at, .state] | @tsv' \
    > "$W/all.tsv" || fetch_error "cannot list the assets of release $TAG"

# Only finished uploads can be downloaded.
awk -F '\t' '$4 == "uploaded"' "$W/all.tsv" | cut -f1-3 > "$W/assets.tsv"
awk -F '\t' '$4 != "uploaded" { print $1 "\t" $4 }' "$W/all.tsv" > "$W/incomplete"

if ! grep -q "^INDEX.zst	" "$W/assets.tsv"; then
    fetch_error "release $TAG has no downloadable INDEX.zst"
fi
gh release download "$TAG" -R "$REPO" -p INDEX.zst -D "$W" >/dev/null ||
    fetch_error "cannot download INDEX.zst of release $TAG"
zstd -dq "$W/INDEX.zst" -o "$W/INDEX" ||
    fetch_error "INDEX.zst of release $TAG does not decompress"

# INDEX -> file<TAB>size. Sections are [name-arch] with version and size.
awk '
    function flush() {
        if (sec != "" && sec != "meta") {
            n = sec
            a = ""
            if (n ~ /-aarch64$/) { a = "aarch64"; sub(/-aarch64$/, "", n) }
            else if (n ~ /-x86_64$/) { a = "x86_64"; sub(/-x86_64$/, "", n) }
            if (a != "") printf "%s-%s-%s.jpkg\t%s\n", n, ver, a, size
        }
    }
    /^\[/ { flush(); sec = $0; gsub(/^\[|\]$/, "", sec); ver = ""; size = ""; next }
    $1 == "version" { v = $0; sub(/^[^"]*"/, "", v); sub(/".*$/, "", v); ver = v }
    $1 == "size" { size = $3 }
    END { flush() }
' "$W/INDEX" | sort > "$W/index.tsv"

errors=0
warnings=0
say() {
    if [ "$1" = ERROR ]; then errors=$((errors + 1)); else warnings=$((warnings + 1)); fi
    printf '%-5s %-8s %s\n' "$1" "$2" "$3"
}

while IFS='	' read -r f state; do
    [ -n "$f" ] && say ERROR incomplete "$f has upload state '$state' and cannot be downloaded"
done < "$W/incomplete"

cut -f1 "$W/assets.tsv" | sort > "$W/all.names"
if ! grep -qxF "INDEX.zst.sig" "$W/all.names"; then
    say ERROR no-sig "the release has no INDEX.zst.sig"
fi

cut -f1 "$W/index.tsv" > "$W/index.names"
grep '\.jpkg	' "$W/assets.tsv" | sort > "$W/jpkg.tsv" || :
cut -f1 "$W/jpkg.tsv" > "$W/jpkg.names"

comm -23 "$W/jpkg.names" "$W/index.names" > "$W/stray"
grep '\.jpkg\.sig$' "$W/all.names" | sed 's/\.sig$//' | comm -23 - "$W/jpkg.names" > "$W/stray-sig" || :
while IFS= read -r f; do
    [ -n "$f" ] && say ERROR stray-sig "$f.sig is on the release without $f"
done < "$W/stray-sig"
comm -13 "$W/jpkg.names" "$W/index.names" > "$W/missing"

while IFS= read -r f; do
    [ -n "$f" ] && say ERROR stray "$f is on the release but not in the INDEX"
done < "$W/stray"
while IFS= read -r f; do
    [ -n "$f" ] && say ERROR missing "$f is in the INDEX but not on the release"
done < "$W/missing"

join -t '	' "$W/index.tsv" "$W/jpkg.tsv" > "$W/both.tsv" || :
while IFS='	' read -r f isize asize uploaded; do
    [ -n "$f" ] || continue
    if [ "$isize" != "$asize" ]; then
        say ERROR size "$f is $asize bytes on the release, $isize in the INDEX"
    fi
    if [ -n "$SINCE" ]; then
        # ISO-8601 UTC timestamps order as strings.
        older=$(printf '%s\n%s\n' "$uploaded" "$SINCE" | sort | head -1)
        if [ "$older" = "$uploaded" ] && [ "$uploaded" != "$SINCE" ]; then
            say WARN old "$f was uploaded $uploaded, before $SINCE"
        fi
    fi
done < "$W/both.tsv"

echo "release $TAG: $(wc -l < "$W/jpkg.names" | tr -d ' ') .jpkg files, $(wc -l < "$W/index.names" | tr -d ' ') INDEX entries, $errors errors, $warnings warnings"
[ "$errors" -eq 0 ] || exit 1
if [ "$STRICT" = 1 ] && [ "$warnings" -gt 0 ]; then exit 1; fi
exit 0
