#!/bin/sh
# Verify the builder image pulled the expected signed toolchain package set.

set -eu

fail() {
    printf 'builder-toolchain-check: %s\n' "$1" >&2
    exit 1
}

package_version() {
    pkg=$1
    meta="/var/db/jpkg/installed/$pkg/metadata.toml"
    [ -f "$meta" ] || fail "$pkg is not installed"
    sed -n 's/^version = "\(.*\)"/\1/p' "$meta" | sed -n '1p'
}

require_package_version() {
    pkg=$1
    want=$2
    got=$(package_version "$pkg")
    [ "$got" = "$want" ] || fail "$pkg version is $got, expected $want"
    printf 'OK package %s-%s\n' "$pkg" "$got"
}

require_target() {
    target=$1
    printf '%s\n' "$llvm_targets" | tr ' ' '\n' | grep -x "$target" >/dev/null 2>&1 ||
        fail "llvm-config --targets-built is missing $target"
}

require_package_version musl 1.2.6-r4
require_package_version toybox 0.8.11-r17
require_package_version zlib 1.4
require_package_version libressl-libs 4.4.1
require_package_version libressl 4.4.1-r1
require_package_version ca-certificates 20261203
require_package_version libnghttp2 1.71.0
require_package_version libcurl 8.24.0
require_package_version curl 8.24.0
require_package_version rust 1.100.1
require_package_version rustdoc 1.100.1
require_package_version rustfmt 1.100.1
require_package_version libcxx 21.1.8
require_package_version jonerix-keys 20261218
require_package_version jpkg 2.2.15
require_package_version jmake 1.2.8
require_package_version m4oxide 0.1.4
require_package_version reforger 0.2.4
require_package_version go 1.27.5
require_package_version nodejs 24.24.0
require_package_version zstd 1.6.0
require_package_version sqlite 3.55.0
require_package_version libllvm 21.1.8
require_package_version clang 21.1.8
require_package_version lld 21.1.8
require_package_version llvm 21.1.8
require_package_version llvm-extra 21.1.8

[ "$(jpkg --version)" = "jpkg 2.2.15" ] ||
    fail "jpkg --version does not report 2.2.15"

[ "$(GOTOOLCHAIN=local go env GOVERSION)" = go1.27.5 ] || fail "wrong Go binary"
[ "$(node --version)" = v24.24.0 ] || fail "wrong Node.js binary"
[ "$(sqlite3 --version | cut -d' ' -f1)" = 3.55.0 ] || fail "wrong SQLite binary"
zstd --version 2>&1 | grep -F '1.6.0' >/dev/null || fail "wrong zstd binary"

for tool in yacc byacc; do
    "/bin/$tool" -V || fail "$tool does not run"
done

clang --version | grep 'clang version 21\.1\.8' >/dev/null 2>&1 ||
    fail "clang --version does not report 21.1.8"

llvm_targets=$(llvm-config --targets-built 2>/dev/null) ||
    fail "llvm-config --targets-built failed"

for target in \
    AArch64 AMDGPU ARM AVR BPF Hexagon Lanai LoongArch Mips MSP430 NVPTX \
    PowerPC RISCV SPIRV Sparc SystemZ VE WebAssembly X86 XCore
do
    require_target "$target"
done
printf 'OK llvm target set: %s\n' "$llvm_targets"

triple=$(clang -dumpmachine 2>/dev/null) ||
    fail "clang -dumpmachine failed"
profile="/lib/clang/21/lib/$triple/libclang_rt.profile.a"
[ -f "$profile" ] || fail "missing profile runtime: $profile"
printf 'OK profile runtime %s\n' "$profile"
