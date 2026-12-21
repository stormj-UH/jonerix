#!/bin/sh
# Image test of ext4-rescue against the reference e2fsprogs.
#
#   tests/image-test.sh EXT4_RESCUE_BINARY
#
# Needs mke2fs, e2fsck, debugfs and dumpe2fs on PATH. Works on image
# files only; needs no privileges and mounts nothing. Prints "ok" or
# "FAIL" per case; the exit status is the number of failures.

X=${1:?usage: image-test.sh EXT4_RESCUE_BINARY}
case $X in /*) ;; *) X=$(pwd)/$X ;; esac
for t in mke2fs e2fsck debugfs dumpe2fs; do
    command -v $t >/dev/null 2>&1 || { echo "reference tool $t not found on PATH" >&2; exit 100; }
done
W=${IMAGE_TEST_WORK:-/tmp/ext4-rescue-test.$$}
rm -rf "$W"; mkdir -p "$W/src" || exit 100
cd "$W" || exit 100
pass=0; fail=0
ok() { pass=$((pass + 1)); echo "ok   - $*"; }
no() { fail=$((fail + 1)); echo "FAIL - $*"; sed 's/^/     | /' "$W/out" 2>/dev/null | tail -10; }
rc() {
    _w=$1; _n=$2; shift 2
    "$@" > "$W/out" 2>&1 < /dev/null; got=$?
    if [ "$got" = "$_w" ]; then ok "$_n (exit $got)"; else no "$_n: exit $got, expected $_w"; fi
}
same() { if cmp -s "$2" "$3"; then ok "$1"; else no "$1: the image changed"; fi; }
ino_of() { debugfs -R "stat $2" "$1" 2>/dev/null | sed -n 's/^Inode: \([0-9]*\).*/\1/p'; }

for i in 1 2 3; do head -c $((i * 20000)) /dev/urandom > "$W/src/f$i"; done
head -c 70000 /dev/urandom > "$W/src/victim"
mkdir "$W/src/d"

rescue_case() { # name, mke2fs args
    img="$W/$1.img"
    # shellcheck disable=SC2086
    mke2fs -q $2 -d "$W/src" "$img" 32M > /dev/null 2>&1 || { no "$1: mke2fs"; return; }
    ino=$(ino_of "$img" /victim)
    # The damage seen in the field: an extent header whose magic is
    # 0x204f. debugfs keeps the inode checksum valid.
    debugfs -w -R "sif <$ino> block[0] 0x0004204f" "$img" > /dev/null 2>&1
    e2fsck -fn "$img" > "$W/out" 2>&1
    if [ $? -ne 0 ] && grep -qi "extent\|header" "$W/out"; then ok "$1: the reference e2fsck sees the damage"
    else no "$1: fixture not damaged"; return; fi
    cp "$img" "$W/keep.img"
    rc 0 "$1: ext4-rescue -n" "$X" -n "$img" "$ino"
    same "$1: -n writes nothing" "$W/keep.img" "$img"
    rc 0 "$1: ext4-rescue" "$X" "$img" "$ino"
    # What is left is what the tool says it leaves: the blocks the file
    # held, still marked in use. No checksum or extent complaint.
    e2fsck -fn "$img" > "$W/out" 2>&1
    if grep -qi "checksum\|extent\|header\|inode $ino" "$W/out"; then no "$1: the reference e2fsck -fn still complains about the inode"
    elif grep -q "Block bitmap differences" "$W/out"; then ok "$1: the reference e2fsck -fn reports only the blocks left in use"
    else no "$1: unexpected e2fsck -fn output"; fi
    size=$(debugfs -R "stat <$ino>" "$img" 2>/dev/null | sed -n 's/.*  Size: \([0-9]*\)$/\1/p' | head -n 1)
    if [ "$size" = 0 ]; then ok "$1: the file is now empty"; else no "$1: size $size"; fi
    debugfs -w -R "rm /victim" "$img" > "$W/out" 2>&1
    if debugfs -R "stat /victim" "$img" 2>&1 | grep -q "File not found"; then ok "$1: the file can be removed"; else no "$1: rm failed"; fi
    e2fsck -fy "$img" > /dev/null 2>&1
    e2fsck -fn "$img" > "$W/out" 2>&1
    if [ $? -eq 0 ]; then ok "$1: clean for the reference e2fsck -fn after e2fsck -fy"; else no "$1: still not clean"; fi
    for f in f1 f2 f3; do
        debugfs -R "cat /$f" "$img" 2>/dev/null | cmp -s - "$W/src/$f" || { no "$1: /$f changed"; return; }
    done
    ok "$1: the other files are intact"
}
rescue_case csum "-t ext4"
rescue_case csum-seed "-t ext4 -O metadata_csum_seed"
rescue_case csum-1k "-t ext4 -b 1024"
rescue_case nocsum "-t ext4 -O ^metadata_csum"
rescue_case nocsum-32bit "-t ext4 -O ^metadata_csum,^64bit"
rescue_case inode128 "-t ext4 -I 128 -O ^metadata_csum"

# Refusals: exit 1 and not one byte written.
refuse() { # name, image, inode
    cp "$2" "$W/keep.img"
    rc 1 "$1: refused" "$X" "$2" "$3"
    same "$1: nothing written" "$W/keep.img" "$2"
}
img="$W/r.img"
mke2fs -q -t ext4 -d "$W/src" "$img" 32M > /dev/null 2>&1
refuse "reserved inode 2" "$img" 2
refuse "reserved inode 7" "$img" 7
refuse "inode beyond the inode count" "$img" 99999999
refuse "an undamaged inode" "$img" "$(ino_of "$img" /f1)"
refuse "a directory" "$img" "$(ino_of "$img" /d)"
rc 2 "no inode number" "$X" "$img"
rc 2 "unknown option" "$X" -x "$img" 12
rc 2 "inode number not a number" "$X" "$img" twelve
mb="$W/mb.img"
mke2fs -q -t ext4 -O meta_bg,^resize_inode -d "$W/src" "$mb" 32M > /dev/null 2>&1
ino=$(ino_of "$mb" /victim)
debugfs -w -R "sif <$ino> block[0] 0x0004204f" "$mb" > /dev/null 2>&1
refuse "meta_bg" "$mb" "$ino"
jr="$W/jr.img"
mke2fs -q -t ext4 -d "$W/src" "$jr" 32M > /dev/null 2>&1
ino=$(ino_of "$jr" /victim)
debugfs -w -R "sif <$ino> block[0] 0x0004204f" "$jr" > /dev/null 2>&1
b=$(debugfs -R "bmap /f1 0" "$jr" 2>/dev/null)
head -c 4096 /dev/urandom > "$W/p1"
printf 'journal_open\njournal_write -b %s %s\njournal_close\n' "$b" "$W/p1" > "$W/cmds"
debugfs -w -f "$W/cmds" "$jr" > /dev/null 2>&1
if dumpe2fs -h "$jr" 2>/dev/null | grep -q needs_recovery; then refuse "journal needs recovery" "$jr" "$ino"
else no "journal fixture has no dirty journal"; fi
rc 0 "ext4-rescue -V" "$X" -V
rc 0 "ext4-rescue -h" "$X" -h

echo "== $pass ok, $fail failed"
[ -n "$IMAGE_TEST_KEEP" ] || rm -rf "$W"
exit $fail
