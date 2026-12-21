#!/bin/sh
# modprobe-shim: hostile names are refused, modules are decompressed into a
# private directory under /run, dependencies load in order. insmod, uname
# are stubs; the "modules" are text files.
. "$(dirname "$0")/lib.sh"
SHIM=$PKG/bin/modprobe-shim
R=$T/root
K=$R/lib/modules/6.99.0-test
mkdir -p "$K/kernel/net" "$K/kernel/drivers" "$R/proc" "$R/run" "$R/tmp"
: > "$R/proc/modules"
mk() { # mk relative/path/name.ko.xz  content
    printf '%s\n' "$2" > "$T/plain.ko"
    xz -c "$T/plain.ko" > "$K/$1"
}
mk kernel/net/llc.ko.xz llc-body
mk kernel/net/stp.ko.xz stp-body
mk kernel/net/garp.ko.xz garp-body
mk kernel/net/8021q.ko.xz 8021q-body
mk kernel/net/nft_numgen.ko.xz numgen-body
mk kernel/drivers/brcmfmac-cyw.ko.xz cyw-body
mk kernel/drivers/secret.ko.xz secret-body
printf 'plain-body\n' > "$K/kernel/drivers/plain.ko"
cat > "$K/modules.dep" <<'DEP'
kernel/net/llc.ko.xz:
kernel/net/stp.ko.xz: kernel/net/llc.ko.xz
kernel/net/garp.ko.xz: kernel/net/stp.ko.xz kernel/net/llc.ko.xz
kernel/net/8021q.ko.xz: kernel/net/garp.ko.xz kernel/net/stp.ko.xz kernel/net/llc.ko.xz
kernel/net/nft_numgen.ko.xz:
kernel/drivers/brcmfmac-cyw.ko.xz:
kernel/drivers/secret.ko.xz:
kernel/drivers/plain.ko:
DEP
cat > "$K/modules.alias" <<'ALIAS'
# Aliases extracted from modules themselves.
alias pci:v*d*sv*sd*bc02sc80i* secret
alias nft-expr-numgen nft_numgen
alias net-pf-99 secret
alias crypto-cbc(aes) secret
ALIAS
stub uname <<'S'
echo 6.99.0-test
S
# insmod stub: record the path, the modes of the file and of its directory,
# and the content; then mark the module as loaded.
stub insmod <<'S'
f=$1
d=$(dirname "$f")
{
    echo "path=$f"
    echo "dirmode=$(ls -ld "$d" | cut -c1-10)"
    echo "filemode=$(ls -l "$f" | cut -c1-10)"
    echo "body=$(cat "$f")"
} >> "$INSMOD_LOG"
n=$(basename "$f" .ko | tr - _)
echo "$n 16384 0 - Live 0x0" >> "$MODPROBE_SHIM_ROOT/proc/modules"
[ "${INSMOD_FAIL:-}" = "$n" ] && exit 1
exit 0
S
export MODPROBE_SHIM_ROOT=$R INSMOD_LOG=$T/insmod.log
PATH=$T/stub:$PATH
export PATH
reset() { : > "$INSMOD_LOG"; : > "$R/proc/modules"; rm -rf "$T/pwn"; }
run() { sh "$SHIM" "$@" >"$T/out" 2>"$T/err"; }
bodies() { grep '^body=' "$INSMOD_LOG" | cut -d= -f2 | tr '\n' ' '; }
leftovers() { ls -A "$R/run" "$R/tmp" | grep -v '^/' | grep -v '^$' | tr '\n' ' '; }

# 1. hostile names: refused, nothing loaded, nothing created
for bad in 'a;b' 'x$(touch '"$T"'/pwn)' '`touch '"$T"'/pwn`' '../secret' 'kernel/drivers/secret' \
           'se.ret' '.*' 'secret|llc' 'sec ret' 'secret.ko' 'a:b' 'crypto-cbc(aes)' 'sécret' \
           'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa' "$(printf 'secret\nllc')"; do
    reset
    run "$bad"; rc=$?
    eq "refuse [$bad] status" 1 "$rc"
    eq "refuse [$bad] loads nothing" "" "$(bodies)"
    check "refuse [$bad] runs nothing" [ ! -e "$T/pwn" ]
    eq "refuse [$bad] leaves nothing" "" "$(leftovers)"
done
reset; run -q -- '.*'; eq "refusal after flags" 1 $?
check "refusal is explained" grep -q 'refused' "$T/err"

# 2. plain load: private directory under /run, removed afterwards
reset; run secret; eq "load secret status" 0 $?
eq "load secret body" "secret-body " "$(bodies)"
p1=$(sed -n 's/^path=//p' "$INSMOD_LOG")
case $p1 in
    "$R"/run/modprobe-shim.????????/secret.ko) ok ;;
    *) fail "module was decompressed to [$p1], not into a private /run directory" ;;
esac
eq "directory is root-only" "drwx------" "$(sed -n 's/^dirmode=//p' "$INSMOD_LOG")"
eq "file is root-only" "-rw-------" "$(sed -n 's/^filemode=//p' "$INSMOD_LOG")"
eq "nothing left behind" "" "$(leftovers)"
reset; run secret
p2=$(sed -n 's/^path=//p' "$INSMOD_LOG")
check "directory name changes from run to run" [ "$p1" != "$p2" ]

# 3. dependencies first, each once
reset; run 8021q; eq "8021q status" 0 $?
eq "dependency order" "llc-body stp-body garp-body 8021q-body " "$(bodies)"
eq "nothing left behind after dependencies" "" "$(leftovers)"

# 4. already loaded: nothing to do
run 8021q; eq "already loaded status" 0 $?
eq "already loaded: no second insmod" 4 "$(grep -c '^path=' "$INSMOD_LOG")"

# 5. dash and underscore are the same name
reset; run brcmfmac_cyw; eq "underscore finds dashed file" "cyw-body " "$(bodies)"
reset; run brcmfmac-cyw; eq "dash finds dashed file" "cyw-body " "$(bodies)"
reset; run nft-numgen; eq "dash finds underscored file" "numgen-body " "$(bodies)"

# 6. aliases: exact patterns only
reset; run -q -- nft-expr-numgen; eq "alias status" 0 $?
eq "alias resolves" "numgen-body " "$(bodies)"
reset; run net-pf-99; eq "alias net-pf-99" "secret-body " "$(bodies)"
reset; run pci; eq "wildcard alias line is not a match" 1 $?

# 7. uncompressed module, unknown module, flags only
reset; run plain; eq "uncompressed status" 0 $?
eq "uncompressed body" "plain-body " "$(bodies)"
reset; run nosuchmodule; eq "unknown module status" 1 $?
reset; run -q; eq "no module named" 0 $?

# 8. insmod failure is reported and still cleaned up
reset; INSMOD_FAIL=secret run secret; eq "insmod failure status" 1 $?
eq "cleaned up after failure" "" "$(leftovers)"

# 9. no private directory: fail, never fall back to /tmp
reset; rmdir "$R/run"; run secret; rc=$?; mkdir "$R/run"
eq "no /run: status" 1 "$rc"
eq "no /run: nothing loaded" "" "$(bodies)"
eq "no /run: /tmp untouched" "" "$(leftovers)"

# 10. the source never names /tmp
check "no /tmp path in the script" sh -c '! grep -v "^#" "$1" | grep -q /tmp' sh "$SHIM"
finish
