#!/bin/sh
# Build the Rust dist tarball for <arch>-jonerix-linux-musl.
#
# Runs as root inside the jonerix builder image; rust-dist.yml starts it
# with this directory mounted.  The rust, rustdoc and rustfmt recipes
# unpack the tarball it writes.
#
#   build-dist.sh OUTDIR           build, copy the tarball to OUTDIR
#   build-dist.sh --patch SRCDIR   only patch an extracted source tree
#   build-dist.sh --check TARBALL  only check a dist tarball in this image
#
# For disconnected builders set RUST_DIST_CACHE to a directory containing
# the pinned source archive and the three native stage0 .tar.xz files.
# DIST_WORK must name a dedicated build directory. DIST_RESUME=1 reuses
# the source and build outputs if their inputs match the initial run.
#
# The tarball embeds parts of the image it is built in, so the image has
# to be current before this runs:
#   clang, lld, libc++    compile the bundled LLVM, rustc and cargo
#   musl                  /lib/libc.a and the crt objects are copied to
#                         lib/rustlib/<triple>/lib/self-contained and go
#                         into every statically linked Rust program
#   libressl, curl, zlib  cargo links libssl, libcrypto, libcurl and libz
#                         dynamically, with the sonames found at build time
#
# The stage0 compiler (see src/stage0 in the source) is downloaded by
# x.py and checked against the hashes in the source tarball, which is
# itself pinned below.
set -eu

RUST_VERSION_PINNED=1.100.1
SRC_SHA256=0478d9d8c0e462dfc51bc277c77dab80de8f93d83a39ad8f258bf92e6678a5ad
SRC_URL="https://static.rust-lang.org/dist/rustc-${RUST_VERSION_PINNED}-src.tar.xz"

HERE=$(cd "$(dirname "$0")" && pwd)

die() {
    echo "build-dist: FATAL: $*" >&2
    exit 1
}

# cargo checks vendored files against .cargo-checksum.json.
# refresh_checksum CRATEDIR FILE
refresh_checksum() {
    json="$1/.cargo-checksum.json"
    [ -f "$json" ] || die "$json is missing"
    [ -f "$1/$2" ] || die "$1/$2 is missing"
    sum=$(sha256sum "$1/$2" | cut -d' ' -f1)
    grep -q "\"$2\":\"[0-9a-f]*\"" "$json" || die "$2 is not listed in $json"
    sed "s|\"$2\":\"[0-9a-f]*\"|\"$2\":\"$sum\"|" "$json" > "$json.new"
    cat "$json.new" > "$json"
    rm -f "$json.new"
    grep -q "\"$2\":\"$sum\"" "$json" || die "could not update $2 in $json"
}

# Run in the top directory of the extracted source.
apply_patches() {
    grep -q "^${RUST_VERSION_PINNED} " version ||
        die "this is not the Rust ${RUST_VERSION_PINNED} source: $(cat version 2>/dev/null)"
    if grep -q 'jonerix-linux-musl' compiler/rustc_target/src/spec/mod.rs; then
        die "this source tree is already patched"
    fi
    list=.jonerix-patched-vendor-files
    : > "$list"
    for p in "$HERE"/[0-9]*.patch; do
        [ -f "$p" ] || die "no patches in $HERE"
        echo "build-dist: applying ${p##*/}"
        patch -p1 < "$p" || die "${p##*/} does not apply"
        sed -n 's|^+++ b/\(vendor/[^/]*\)/\(.*\)$|\1 \2|p' "$p" >> "$list"
    done
    while read -r crate file; do
        refresh_checksum "$crate" "$file"
        echo "build-dist: checksum refreshed: $crate/$file"
    done < "$list"
    rm -f "$list"
    for a in aarch64 x86_64; do
        grep -q "(\"$a-jonerix-linux-musl\", ${a}_jonerix_linux_musl)," \
            compiler/rustc_target/src/spec/mod.rs ||
            die "$a-jonerix-linux-musl is missing from the target table"
        [ -f "compiler/rustc_target/src/spec/targets/${a}_jonerix_linux_musl.rs" ] ||
            die "${a}_jonerix_linux_musl.rs is missing"
    done
}

# Stop before the long build when the image would give a wrong result.
check_musl_stamp() {
    strings "$1" | grep -Fx '1.2.6-jonerix-1.2.5-r4' >/dev/null ||
        die "$1 does not contain the Jonerix 1.2.5 musl r4 stamp"
}

preflight() {
    for t in clang clang++ llvm-ar llvm-ranlib cmake ninja python3 curl \
             pkg-config curl-config patch sha256sum tar xz; do
        command -v "$t" >/dev/null 2>&1 || die "$t is not in the builder image"
    done

    cv=$(clang --version | sed -n '1s/.*clang version \([0-9][0-9.]*\).*/\1/p')
    case "$cv" in
        21.1.[0-5])
            die "clang $cv miscompiles AArch64 code at -O3 (llvm-project issue 166870, fixed in 21.1.6); rebuild the builder image first" ;;
    esac

    lv=$(sed -n 's/^#[[:space:]]*define[[:space:]]*LIBRESSL_VERSION_TEXT[[:space:]]*"LibreSSL \([0-9.]*\)".*/\1/p' /include/openssl/opensslv.h)
    case "$lv" in
        4.4.*) ;;
        *) die "LibreSSL '$lv' in the image; patch 0002 and the sonames cargo is meant to link (libssl.so.60, libcrypto.so.57) are for 4.4.x" ;;
    esac

    # curl-sys builds its bundled curl 8.21.0 into cargo unless both of
    # these succeed (cargo enables the http2 feature of the curl crate).
    pkg-config --exists libcurl ||
        die "pkg-config does not find libcurl; cargo would embed the bundled curl"
    curl-config --features | grep -q HTTP2 ||
        die "curl-config reports no HTTP2; cargo would embed the bundled curl"
    pkg-config --exists zlib ||
        echo "build-dist: note: pkg-config does not find zlib, libz-sys will try -lz"

    grep -qx 'version = "1.2.6-r4"' /var/db/jpkg/installed/musl/metadata.toml ||
        die "the Rust sysroot requires musl 1.2.6-r4"
    [ -f /lib/libc.a ] || die "/lib/libc.a is missing (musl static library)"

    check_musl_stamp /lib/libc.a
    check_musl_stamp /lib/libc.so
    echo "build-dist: clang $cv, LibreSSL $lv, libcurl $(pkg-config --modversion libcurl)"
    echo "build-dist: musl $(strings /lib/libc.a | grep -m1 '^1\.[0-9.]*-jonerix' || echo '(no version string)')"
    jpkg list 2>/dev/null | grep -E '^(musl|llvm|libllvm|clang|lld|libcxx|libressl|curl|libnghttp2|zlib) ' || true
}

fetch_source() {
    if [ -n "${RUST_DIST_CACHE:-}" ]; then
        cp "$RUST_DIST_CACHE/${SRC_URL##*/}" rustc-src.tar.xz
    else
        curl -fsSL -o rustc-src.tar.xz "$SRC_URL"
    fi
    sum=$(sha256sum rustc-src.tar.xz | cut -d' ' -f1)
    [ "$sum" = "$SRC_SHA256" ] ||
        die "rustc-${RUST_VERSION_PINNED}-src.tar.xz has sha256 $sum, expected $SRC_SHA256"
    mkdir rust-src
    tar xJf rustc-src.tar.xz -C rust-src --strip-components=1
    rm -f rustc-src.tar.xz
}

# x.py trusts files already in its cache. Verify each stage0 component
# against the stage0 manifest in the pinned source before putting it there.
seed_stage0() {
    date0=$(sed -n 's/^compiler_date=//p' src/stage0)
    case "$date0" in ????-??-??) ;; *) die "invalid stage0 date" ;; esac
    mkdir -p "build/cache/$date0"
    for component in rustc rust-std cargo; do
        prefix="dist/$date0/$component-"
        suffix="-$ARCH-unknown-linux-musl.tar.xz"
        row=$(grep -F "$prefix" src/stage0 | grep -F -e "$suffix=") ||
            die "missing $component for $ARCH in src/stage0"
        name=${row%%=*}
        name=${name##*/}
        hash=${row#*=}
        [ "${#hash}" -eq 64 ] || die "bad stage0 pin for $component"
        cp "$RUST_DIST_CACHE/$name" "build/cache/$date0/$name.part"
        got=$(sha256sum "build/cache/$date0/$name.part")
        [ "${got%% *}" = "$hash" ] || die "bad stage0 checksum for $name"
        mv "build/cache/$date0/$name.part" "build/cache/$date0/$name"
        echo "build-dist: verified $name"
    done
}

# The build triple is <arch>-unknown-linux-musl, the triple of the stage0
# compiler; host and target are the jonerix triple: stage0 builds a
# stage1 compiler for the build triple, which then cross-builds the
# dist.  The bundled LLVM is therefore built twice.
write_config() {
    cat > bootstrap.toml <<CONF
profile = "dist"
change-id = 999999

[build]
build = "${ARCH}-unknown-linux-musl"
# Trailing tag of the rustc --version output.
description = "jonerix"
target = ["${TRIPLE}"]
host = ["${TRIPLE}"]
# false: cargo links the system libssl, libcrypto, libcurl and libz.
cargo-native-static = false
extended = true
tools = ["cargo", "rustdoc", "rustfmt"]
docs = false
compiler-docs = false

[llvm]
# The LLVM bundled with the Rust source, as a shared library next to
# librustc_driver.  The libllvm package of the system is not used.
link-shared = true
download-ci-llvm = false
optimize = true
assertions = false
ninja = true
targets = "X86;AArch64"
experimental-targets = ""
cflags = "--rtlib=compiler-rt --unwindlib=libunwind"
cxxflags = "--rtlib=compiler-rt --unwindlib=libunwind -stdlib=libc++"
ldflags = "--rtlib=compiler-rt --unwindlib=libunwind -fuse-ld=lld"

[rust]
codegen-units = 1
codegen-units-std = 1
debug = false
debug-assertions = false
debug-logging = false
optimize = true
channel = "stable"
lld = true
llvm-tools = false
omit-git-hash = true
# The dist profile turns warnings into errors; upstream only tests that
# with its own toolchain and targets.
deny-warnings = false
# The dist profile of 1.100.1 compresses debug sections (zlib), which
# 1.95.0 did not; keep the 1.95.0 behaviour.
compress-debuginfo = "off"

[target.${TRIPLE}]
cc = "clang"
cxx = "clang++"
ar = "llvm-ar"
ranlib = "llvm-ranlib"
linker = "clang"
musl-root = "/"
crt-static = false
llvm-libunwind = "system"

[target.${ARCH}-unknown-linux-musl]
cc = "clang"
cxx = "clang++"
ar = "llvm-ar"
ranlib = "llvm-ranlib"
linker = "clang"
musl-root = "/"
crt-static = false
llvm-libunwind = "system"
CONF
}

needed() {
    "$READELF" -d "$1" | sed -n 's/.*(NEEDED).*\[\(.*\)\].*/\1/p'
}

# check_dist TARBALL: refuse a tarball that is not what the recipes expect.
check_dist() {
    chk="$WORK/check"
    sys="$WORK/sysroot"
    rm -rf "$chk" "$sys"
    mkdir "$chk" "$sys"
    tar xzf "$1" -C "$chk" --strip-components=1
    for c in rustc "rust-std-${TRIPLE}" cargo; do
        [ -d "$chk/$c" ] || die "component $c is missing from the tarball"
        cp -R "$chk/$c/." "$sys/"
    done
    [ -x "$chk/rustc/bin/rustdoc" ] || die "rustdoc is missing from the tarball"
    [ -x "$chk/rustfmt-preview/bin/rustfmt" ] || [ -x "$chk/rustfmt/bin/rustfmt" ] ||
        die "rustfmt is missing from the tarball"

    [ "$("$sys/bin/rustc" --print host-tuple)" = "$TRIPLE" ] ||
        die "rustc host does not match $TRIPLE"
    for target in aarch64-jonerix-linux-musl x86_64-jonerix-linux-musl; do
        "$sys/bin/rustc" --print target-list | grep -qx "$target" ||
            die "rustc is missing the builtin $target target"
    done
    v=$("$sys/bin/rustc" --version)
    echo "build-dist: $v"
    case "$v" in
        "rustc ${RUST_VERSION_PINNED} "*"(jonerix)") ;;
        *) die "unexpected rustc version string: $v" ;;
    esac

    cv=$("$sys/bin/cargo" -vV) || die "the new cargo does not run in this image"
    echo "$cv"
    echo "$cv" | grep -q "^cargo ${RUST_VERSION_PINNED} " || die "unexpected cargo version"
    echo "$cv" | grep -q '^libcurl: .* system ' ||
        die "cargo was built with its bundled curl instead of the system libcurl"

    READELF=$(command -v llvm-readelf || command -v readelf || true)
    if [ -n "$READELF" ]; then
        libs=$(needed "$sys/bin/cargo" | tr '\n' ' ')
        echo "build-dist: cargo NEEDED: $libs"
        for l in libssl.so.60 libcrypto.so.57 libcurl.so.4 libz.so.1; do
            case " $libs " in
                *" $l "*) ;;
                *) die "cargo does not link $l dynamically" ;;
            esac
        done
        for f in "$sys/bin/cargo" "$sys/bin/rustc" "$sys"/lib/librustc_driver-*.so "$sys"/lib/libLLVM.so.*; do
            [ -f "$f" ] || die "$f is missing from the dist"
            for l in $(needed "$f"); do
                [ -e "/lib/$l" ] || [ -e "$sys/lib/$l" ] ||
                    die "${f##*/} needs $l, which is neither in /lib nor in the dist"
            done
        done
    else
        die "readelf is required to verify the compiler and Cargo"
    fi

    sc="$sys/lib/rustlib/${TRIPLE}/lib/self-contained"
    for f in libc.a crt1.o Scrt1.o rcrt1.o crti.o crtn.o; do
        cmp -s "$sc/$f" "/lib/$f" || die "self-contained/$f differs from /lib/$f"
    done
    check_musl_stamp "$sc/libc.a"
    [ -f "$sc/libunwind.a" ] || die "self-contained/libunwind.a is missing"

    cat > "$WORK/hello.rs" <<'HELLO'
fn main() {
    let v: Vec<u64> = (1..=10).collect();
    println!("hello {}", v.iter().sum::<u64>());
}
HELLO
    # Rust's linker_messages lint ignores -D warnings. Deny it explicitly
    # so a new linker diagnostic fails the archive check.
    "$sys/bin/rustc" -O -D warnings -D linker-messages -C linker=clang \
        -o "$WORK/hello-static" "$WORK/hello.rs"
    [ "$("$WORK/hello-static")" = "hello 55" ] || die "statically linked test program failed"
    "$READELF" -hl -d "$WORK/hello-static" > "$WORK/hello-static.elf"
    if grep -Eq 'INTERP|NEEDED' "$WORK/hello-static.elf"; then
        die "static test depends on a dynamic loader or library"
    fi
    if [ "$ARCH" = aarch64 ]; then
        grep -Eq 'Type:[[:space:]]+EXEC' "$WORK/hello-static.elf" ||
            die "expected a non-PIE static executable on aarch64"
    fi
    "$sys/bin/rustc" -O -D warnings -D linker-messages -C linker=clang \
        -C target-feature=-crt-static -o "$WORK/hello-dynamic" "$WORK/hello.rs"
    [ "$("$WORK/hello-dynamic")" = "hello 55" ] || die "dynamically linked test program failed"
    "$READELF" -l "$WORK/hello-dynamic" > "$WORK/hello-dynamic.elf"
    grep -q 'INTERP' "$WORK/hello-dynamic.elf" || die "dynamic test has no loader"
    echo "build-dist: static and dynamic links passed with -D linker-messages"
    rm -rf "$chk" "$sys"
}

ARCH=$(uname -m)
TRIPLE="${ARCH}-jonerix-linux-musl"
WORK=${DIST_WORK:-/tmp/rust-dist}

case "${1:-}" in
    --patch)
        [ -n "${2:-}" ] || die "usage: build-dist.sh --patch SRCDIR"
        cd "$2"
        apply_patches
        exit 0
        ;;
    --check)
        [ -f "${2:-}" ] || die "usage: build-dist.sh --check TARBALL"
        mkdir -p "$WORK"
        check_dist "$(cd "$(dirname "$2")" && pwd)/${2##*/}"
        echo "build-dist: ${2##*/} passes the checks in this image"
        exit 0
        ;;
    ""|-*)
        die "usage: build-dist.sh OUTDIR | --patch SRCDIR | --check TARBALL"
        ;;
esac

OUT=$1
[ -d "$OUT" ] || die "$OUT is not a directory"
[ "${RUST_VERSION:-$RUST_VERSION_PINNED}" = "$RUST_VERSION_PINNED" ] ||
    die "asked for Rust ${RUST_VERSION}, but source hash and patches here are for ${RUST_VERSION_PINNED}"
case "$ARCH" in
    x86_64|aarch64) ;;
    *) die "unsupported machine $ARCH" ;;
esac

# x.py and the configure scripts want sh and bash; the image has mksh.
[ -e /bin/sh ] || ln -sf mksh /bin/sh
[ -e /bin/bash ] || ln -sf mksh /bin/bash
# The stage0 rustc and cargo from rust-lang.org need libgcc_s.so.1 for
# the unwinder only; libunwind provides those symbols.
[ -e /lib/libgcc_s.so.1 ] || ln -sf libunwind.so.1 /lib/libgcc_s.so.1
[ -e /lib/libstdc++.so.6 ] || ln -sf libc++.so.1 /lib/libstdc++.so.6
# Kernel headers (jonerix-headers) for the LLVM build.
if [ ! -f /include/asm/unistd.h ]; then
    jpkg update
    jpkg install --force jonerix-headers
fi

preflight

case "$WORK" in /*) ;; *) die "DIST_WORK must be an absolute path" ;; esac
mkdir -p "$WORK"
cd "$WORK"
if [ "${DIST_RESUME:-0}" = 1 ]; then
    [ -f .dist-inputs ] || die "no prepared source in $WORK"
    sha256sum -c .dist-inputs || die "source inputs changed, use a fresh DIST_WORK"
    cd rust-src
else
    [ ! -e rust-src ] || die "source exists, set DIST_RESUME=1 or choose a fresh DIST_WORK"
    fetch_source
    cd rust-src
    apply_patches
    write_config
    sha256sum "$HERE/build-dist.sh" "$HERE"/[0-9]*.patch "$PWD/bootstrap.toml" > ../.dist-inputs
fi
if [ -n "${RUST_DIST_CACHE:-}" ]; then
    seed_stage0
    export CARGO_NET_OFFLINE=true
fi

export OPENSSL_DIR=/
export OPENSSL_INCLUDE_DIR=/include
export OPENSSL_LIB_DIR=/lib
export PKG_CONFIG_ALLOW_CROSS=1
set -- dist --stage 2
if [ -n "${DIST_JOBS:-}" ]; then
    case "$DIST_JOBS" in 0|*[!0-9]*) die "invalid DIST_JOBS" ;; esac
    set -- "$@" -j "$DIST_JOBS"
fi
BOOTSTRAP_SKIP_TARGET_SANITY=1 python3 x.py "$@"

TARBALL="build/dist/rust-${RUST_VERSION_PINNED}-${TRIPLE}.tar.gz"
ls -l build/dist/
[ -f "$TARBALL" ] || die "$TARBALL was not produced"
# A tarball that fails the checks stays in OUTDIR/unchecked, which the
# workflow keeps as an artifact instead of uploading it to the release.
mkdir -p "$OUT/unchecked"
cp "$TARBALL" "$OUT/unchecked/"
check_dist "$PWD/$TARBALL"
mv "$OUT/unchecked/${TARBALL##*/}" "$OUT/"
rmdir "$OUT/unchecked"
echo "build-dist: sha256 $(sha256sum "$TARBALL" | cut -d' ' -f1)  ${TARBALL##*/}"
