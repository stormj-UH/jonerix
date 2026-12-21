#!/bin/sh
# Test the installed files, then run the remaining offline source suites.
set -eu
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
case "${1:-inhouse}" in
    inhouse) suites="jfsck reforger readlineoxide" ;;
    readlineoxide) suites=readlineoxide ;;
    *) exit 1 ;;
esac
filesystem_and_build_tools() {
    for n in blkid chattr lsattr; do
        [ "$(readlink "/bin/$n")" = toybox ]
    done
    [ "$(readlink /bin/fsck.ext4)" = e2fsck ]
    [ "$(readlink /bin/make)" = jmake ]
    [ "$(readlink /bin/m4)" = m4oxide ]
    probe() {
        img=$1
        code=$2
        diagnostic=$3
        shift 3
        cp "/images/$img" check.img
        rc=0
        "$@" check.img >log 2>&1 || rc=$?
        if [ "$rc" != "$code" ] || ! grep -F "$diagnostic" log; then
            cat log >&2
            echo "Unexpected result for $* ($rc)" >&2
            exit 1
        fi
        cmp "/images/$img" check.img
        printf '%s unchanged after %s\n' "$img" "$*"
    }
    for img in fat0 fat229; do
        probe "$img" 4 lost_clusters jfsck -y -t vfat
    done
    probe journal 4 'unsupported journal' jfsck -y
    probe dir 1 'indexed directory' tune2fs -L change -O '^dir_index'
    probe dir 1 'indexed directory' tune2fs -O '^has_journal,^dir_index'
    probe dir 8 'indexed directory' debugfs -w -R 'mkdir /htree/fresh'
    probe dir 8 'indexed directory' debugfs -w -R 'rm /htree/f1'
    probe dir 8 'indexed directory' debugfs -w -R 'ln /htree/f1 /htree/copy'
    probe dir 8 'indexed directory' debugfs -w -R 'symlink /htree/f1 /htree/sym'
    probe dir 8 'indexed directory' debugfs -w -R 'write log /htree/new'
    probe dir 8 'indexed directory' debugfs -w -R 'rmdir /htree/empty'
    printf 'parts = north east\nall:\n\t@echo $(addprefix tile-,$(parts))\n' > Makefile
    [ "$(make all)" = "tile-north tile-east" ]
    [ "$(printf 'eval(23*7)\n' | m4)" = 161 ]
    printf 'syscmd(touch unsafe)\n' | m4 --safe >log 2>&1
    grep -F "disabled in --safe mode" log
    [ ! -e unsafe ]
}
if [ "$suites" != readlineoxide ]; then
    filesystem_and_build_tools
fi
cat >test.c <<'C'
#include <readline/readline.h>
#include <readline/history.h>
#include <string.h>
int main(void) {
    using_history();
    add_history("north");
    HIST_ENTRY *e = history_get(history_base);
    if (history_length != 1 || !e || strcmp(e->line, "north")) return 1;
    clear_history();
    return history_length != 0;
}
C
for lib in history readline; do
    clang -Wall -Werror test.c -o test -l"$lib"
    ./test
done
for n in $suites; do
    mkdir "$n"
    (
        cd "$n"
        tar xzf /workspace/sources/"$n"-*.tar.gz --strip-components=1
        cargo test --workspace --frozen --offline >test.log 2>&1 || {
            tail -50 test.log >&2
            exit 1
        }
        grep '^test result:' test.log
        if [ "$n" = readlineoxide ]; then
            CFLAGS="-Wall -Wextra -Werror" READLINEOXIDE_LINK=dynamic READLINEOXIDE_LIBDIR=/lib sh tests/run-simulations.sh
            CFLAGS="-Wall -Wextra -Werror" READLINEOXIDE_LINK=static sh tests/run-simulations.sh
        fi
    )
done
echo "In-house tests passed on $(uname -m)"
