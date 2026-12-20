#!/bin/sh
# ci-build-aarch64.sh — Run inside ghcr.io/stormj-uh/jonerix:builder-arm64 container
# Mounts: /workspace (repo), /var/cache/jpkg (output), /var/cache/jpkg-published, /jpkg-bin
# Env: PKG_INPUT (optional package name to target), REBUILD_INPUT (optional boolean)
set -e

# A Go build must use the Go that the dependency step installed. Without
# this, a go.mod asking for a newer release makes the go command download
# that toolchain from the network in the middle of a package build.
export GOTOOLCHAIN=local

# Ensure the clang cfg exists (written by the clang package; recreate if
# absent). jonerix clang loads /etc/clang/<triple>.cfg by default
# (CLANG_CONFIG_FILE_SYSTEM_DIR=/etc/clang) and the builder image's
# /bin/clang wrapper also passes it with --config. Historical note from the
# Alpine-based image, whose clang did not load it: cmake-based recipes must pass
# -DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY and explicit linker flags
# to avoid the missing crtbeginS.o / libgcc failure.
CLANG_TRIPLE=$(clang -dumpmachine 2>/dev/null || echo "aarch64-jonerix-linux-musl")
CLANG_CFG="/etc/clang/${CLANG_TRIPLE}.cfg"
if [ ! -f "$CLANG_CFG" ]; then
    mkdir -p /etc/clang
    printf -- '--rtlib=compiler-rt\n--unwindlib=libunwind\n-fuse-ld=lld\n' > "$CLANG_CFG"
    echo "clang: created $CLANG_CFG"
fi

# AArch64 -O3 workaround for LLVM 21.0 to 21.1.5 (see the sourced file).
# Applied before anything is compiled, the jpkg tool below included, and
# again after every dependency step.
. /workspace/scripts/llvm-o3-workaround.sh
aarch64_o3_workaround

# Get jpkg binary: prefer host cache, then compile from source.
# Always build from source on cache miss so the binary matches the current
# repo checkout (important for new features like RECIPE_DIR).
if [ -f /jpkg-bin/jpkg ] && [ -f /jpkg-bin/jpkg-local ]; then
    install -m 755 /jpkg-bin/jpkg /bin/jpkg
    install -m 755 /jpkg-bin/jpkg-local /bin/jpkg-local
    install -m 755 /workspace/packages/core/jpkg/bin/jpkg-conform /bin/jpkg-conform
    echo "jpkg: using cached binary"
else
    cd /workspace/packages/core/jpkg
    TRIPLE=$(rustc -vV | sed -n 's/^host: //p')
    RUSTFLAGS="-C strip=symbols -C target-feature=+crt-static" \
        cargo build --release --frozen --target "$TRIPLE" --bin jpkg --bin jpkg-local
    for b in "target/$TRIPLE/release/jpkg" "target/$TRIPLE/release/jpkg-local"; do
        python3 -c "import sys; p=sys.argv[1]; d=open(p,'rb').read(); n=d.count(b'/lib64'); open(p,'wb').write(d.replace(b'/lib64', b'/lib\x00\x00')); print(f'{p}: {n} /lib64 refs nulled', file=sys.stderr)" "$b" || true
    done
    install -m 755 "target/$TRIPLE/release/jpkg" /bin/jpkg
    install -m 755 "target/$TRIPLE/release/jpkg-local" /bin/jpkg-local
    install -m 755 bin/jpkg-conform /bin/jpkg-conform
    cp "target/$TRIPLE/release/jpkg" /jpkg-bin/jpkg
    cp "target/$TRIPLE/release/jpkg-local" /jpkg-bin/jpkg-local
    cd /workspace
fi


[ -f /lib/libssp_nonshared.a ] || printf '!<arch>\n' > /lib/libssp_nonshared.a

# Provide GCC-style crtbegin/crtend names by symlinking LLVM's compiler-rt
# CRT objects.  The linker searches /lib for these; compiler-rt ships them
# under /lib/clang/21/lib/linux/ with arch-suffixed names.
ARCH=$(uname -m)
RT_DIR="/lib/clang/21/lib/linux"
if [ -f "$RT_DIR/clang_rt.crtbegin-${ARCH}.o" ]; then
    [ -f /lib/crtbegin.o ]  || ln -s "$RT_DIR/clang_rt.crtbegin-${ARCH}.o" /lib/crtbegin.o
    [ -f /lib/crtbeginS.o ] || ln -s "$RT_DIR/clang_rt.crtbegin-${ARCH}.o" /lib/crtbeginS.o
    [ -f /lib/crtbeginT.o ] || ln -s "$RT_DIR/clang_rt.crtbegin-${ARCH}.o" /lib/crtbeginT.o
    [ -f /lib/crtend.o ]    || ln -s "$RT_DIR/clang_rt.crtend-${ARCH}.o"   /lib/crtend.o
    [ -f /lib/crtendS.o ]   || ln -s "$RT_DIR/clang_rt.crtend-${ARCH}.o"   /lib/crtendS.o
fi

# Ensure GCC compat symlinks exist (cargo/rustc need libgcc_s.so.1 for unwinding)
[ -f /lib/libgcc_s.so.1 ] || ln -sf libunwind.so.1 /lib/libgcc_s.so.1 2>/dev/null || true
[ -f /lib/libstdc++.so.6 ] || ln -sf libc++.so.1 /lib/libstdc++.so.6 2>/dev/null || true

# Ensure bsdtar/tar is functional. Some published libarchive artifacts were built
# against OpenSSL 3 or older lz4 sonames, while jonerix ships LibreSSL and the
# current lz4 package set. Repair the stale tool before jpkg or package recipes try
# to extract sources.
if ! bsdtar --version >/dev/null 2>&1; then
    if [ -x /workspace/tools/bsdtar-static-aarch64 ]; then
        install -m 755 /workspace/tools/bsdtar-static-aarch64 /bin/bsdtar
        echo "bsdtar: restored static fallback (dynamic libarchive artifact expects OpenSSL 3)"
    fi
fi

if ! tar --version >/dev/null 2>&1; then
    if bsdtar --version >/dev/null 2>&1; then
        ln -sf /bin/bsdtar /bin/tar
        echo "tar: linked to bsdtar fallback"
    elif command -v toybox >/dev/null 2>&1; then
        ln -sf /bin/toybox /bin/tar
        echo "tar: linked to toybox fallback"
    fi
fi

if ! bsdtar --version >/dev/null 2>&1 && \
   ! /bin/toybox tar --help >/dev/null 2>&1 && \
   ! tar --version >/dev/null 2>&1; then
    echo "FATAL: no usable tar implementation found"
    exit 1
fi

if [ -z "${JPKG_SOURCE_CACHE:-}" ] && [ -d /workspace/sources ]; then
    # /workspace is the repo checkout. scripts/local-build-*.sh bind-mount
    # the host clone here, so /workspace/sources must never be modified.
    # Checkouts without LFS content (publish-packages.yml uses lfs:false;
    # build hosts may lack git-lfs) hold ~130-byte pointer files that jpkg
    # would copy and then reject on the hash check. Point jpkg at a symlink
    # view that leaves the pointers out, so it falls through to each
    # recipe's source.url for those.
    JPKG_SOURCE_CACHE=$(sh /workspace/scripts/source-cache-view.sh \
        /workspace/sources /tmp/jpkg-source-cache ci-build)
    export JPKG_SOURCE_CACHE
fi

install_cached_pkg_if_available() {
    pkg="$1"
    cached_pkg=$(latest_cached_jpkg "$pkg" aarch64)
    if [ -z "$cached_pkg" ] || [ ! -f "$cached_pkg" ]; then
        return 1
    fi
    echo "=== Installing cached ${pkg}: $(basename "$cached_pkg") ==="
    hdr_len=$(od -An -v -tu4 -N4 -j8 "$cached_pkg" | tr -d ' ')
    skip=$((12 + hdr_len))
    tail -c +$((skip + 1)) "$cached_pkg" | zstd -dc | bsdtar xpf - -C /
    return 0
}

jpkg_version_key() {
    case "$1" in
        *-r[0-9]*) printf '%s\n' "$1" ;;
        *)         printf '%s-r0\n' "$1" ;;
    esac
}

# First-character class a cached package's version must start with: a
# digit, plus the first letter of the recipe's own version for the few
# packages whose versions are not numeric (mksh R59c).  Used by
# latest_cached_jpkg so `wayland` does not also match
# wayland-protocols-*.jpkg (or `llvm` match llvm-extra-*.jpkg).
cached_version_class() {
    first=$(sed -n 's/^version[ 	]*=[ 	]*"\(.\).*/\1/p' \
        /workspace/packages/*/"$1"/recipe.toml 2>/dev/null | head -n 1)
    case "$first" in
        ''|[0-9]) printf '%s\n' '[0-9]' ;;
        *)        printf '[0-9%s]\n' "$first" ;;
    esac
}

latest_cached_jpkg() {
    pkg="$1"
    arch="$2"
    # The version must start with a digit (or the recipe's own leading
    # letter, see cached_version_class) so `latest_cached_jpkg wayland`
    # does not also match wayland-protocols-*.jpkg; otherwise the
    # alphabetically-last name wins and the wrong package gets installed
    # as a build-dep (foot/wlroots builds, 2026-05-16).
    vclass=$(cached_version_class "$pkg")
    cands=$(for f in /var/cache/jpkg/${pkg}-${vclass}*-"${arch}".jpkg \
             /var/cache/jpkg-published/${pkg}-${vclass}*-"${arch}".jpkg; do
        [ -f "$f" ] || continue
        base=$(basename "$f")
        rest=${base#${pkg}-}
        ver=${rest%-${arch}.jpkg}
        printf '%s\t%s\n' "$(jpkg_version_key "$ver")" "$f"
    done)
    [ -n "$cands" ] || return 0
    # This also selects onetrueawk itself before awk is installed.
    # Compare exact keys in input order so fresh output wins a tie.
    # Toybox sort does not reliably honour a second sort key.
    best=$(printf '%s\n' "$cands" | cut -f1 | sort -V | tail -n 1)
    while IFS="$(printf '\t')" read -r key path; do
        if [ "$key" = "$best" ]; then
            printf '%s\n' "$path"
            return 0
        fi
    done <<EOF
$cands
EOF
    return 1
}

have_working_expr() {
    /bin/expr 1 + 1 >/dev/null 2>&1 &&
    /bin/expr length expr >/dev/null 2>&1 &&
    /bin/expr xexpr : 'x\(.*\)' >/dev/null 2>&1
}

# /bin/install GNU-compat shim: toybox install lacks -c (GNU's "copy"
# flag, which is the default on toybox anyway — just needs to be
# stripped before toybox parses argv). autoconf-generated Makefiles
# emit `install -c -m 644 src dst`, and toybox parses `-c` as the
# destination. Reproduced on Python 3.14.3 build 2026-04-17.
echo "== installing /bin/install GNU-compat shim =="
clang -Os --rtlib=compiler-rt --unwindlib=libunwind -fuse-ld=lld \
    -o /bin/install /workspace/scripts/install-shim.c

# Update package index
jpkg update

# Ensure jmake is the latest version. `jpkg install --force` only
# reinstalls the currently-installed version — it does NOT upgrade.
# Use `jpkg upgrade jmake` to pull the newest from INDEX (needed for
# every jmake fix since 1.0.4: VPATH expansion (1.0.5), GNUmakefile
# preference (1.0.6), ifeq-colon dispatch (1.0.7)). Critical for
# Python 3.14 build perf AND Ruby 3.4 configure's GNU-make detection.
if install_cached_pkg_if_available jmake; then
    ln -sf jmake /bin/make 2>/dev/null || true
else
    jpkg upgrade jmake 2>&1 | tail -5
fi

# exproxide — clean-room Rust `expr(1)`. Autoconf-generated
# configure scripts call `expr` at probe time (unbound, libevent,
# and anything else with `expr "x$FOO"` checks); toybox's expr
# applet is not compatible enough for those builders, so flip
# /bin/expr to exproxide up front and fail loudly if it regresses.
echo "=== Installing exproxide for /bin/expr ==="
if install_cached_pkg_if_available exproxide; then
    ln -sf exproxide /bin/expr 2>/dev/null || true
else
    jpkg install --force exproxide 2>&1 | tail -5 || echo "exproxide install failed"
fi
if ! have_working_expr; then
    echo "FATAL: exproxide failed the minimal autoconf expr probe set"
    exit 1
fi

# onetrueawk — the builder image is intentionally sparse, but this
# script uses awk to read recipe metadata and build-order entries.
echo "=== Installing onetrueawk for build-script metadata parsing ==="
if install_cached_pkg_if_available onetrueawk; then
    :
else
    jpkg install --force onetrueawk 2>&1 | tail -n 5 || echo "onetrueawk install failed"
fi
if ! command -v awk >/dev/null 2>&1; then
    echo "FATAL: awk is required by ci-build-aarch64.sh"
    exit 1
fi

# jonerix-autotools-vendor — provides /etc/jonerix-config.site so every
# autotools ./configure call identifies the build as
# aarch64-jonerix-linux-musl via ac_cv_build/ac_cv_host (without it,
# config.guess from the upstream tarball spits out *-unknown-linux-musl).
# Tier-2 OS-identity sweep: one CI-side knob makes every autoconf recipe
# self-identify, without bumping rN on every recipe separately.
echo "=== Installing jonerix-autotools-vendor for ./configure triple detection ==="
if install_cached_pkg_if_available jonerix-autotools-vendor; then
    :
elif jpkg install --force jonerix-autotools-vendor 2>&1 | tail -5; then
    :
else
    echo "ci-build: WARN jonerix-autotools-vendor install failed; configure will see *-unknown-* triples"
fi
if [ -f /etc/jonerix-config.site ]; then
    export CONFIG_SITE=/etc/jonerix-config.site
    echo "ci-build: CONFIG_SITE=$CONFIG_SITE"
fi

# Meson is bootstrapped from its upstream source tarball to avoid depending
# on pip/SSL support in older builder images.
/workspace/scripts/bootstrap-meson.sh

ensure_bootstrap_llvm() {
    if [ -x /bin/clang-21 ] && { [ -x /bin/clang++-21 ] || [ -x /bin/clang++ ]; } && [ -x /bin/ld.lld ]; then
        return 0
    fi
    echo "cmake: repairing stale LLVM toolchain from published packages"
    jpkg install --force llvm
    if [ ! -x /bin/clang++-21 ] && [ -x /bin/clang++ ]; then
        ln -sf clang++ /bin/clang++-21
    fi
    if [ ! -x /bin/clang-21 ] || { [ ! -x /bin/clang++-21 ] && [ ! -x /bin/clang++ ]; } || [ ! -x /bin/ld.lld ]; then
        echo "FATAL: llvm package repair did not restore clang-21/clang++/ld.lld"
        exit 1
    fi
}

ensure_bootstrap_cmake_pkg() {
    if cmake --version >/dev/null 2>&1; then
        return 0
    fi
    echo "cmake: repairing stale cmake from published package"
    if jpkg install --force cmake >/dev/null 2>&1 && cmake --version >/dev/null 2>&1; then
        return 0
    fi
    return 1
}

# Some older published builder images have a broken packaged cmake and no apk.
# Build a temporary bootstrap cmake from the vendored source tarball, then use
# it to rebuild the final cmake package cleanly.
if [ "${PKG_INPUT:-}" = "cmake" ]; then
    if ensure_bootstrap_cmake_pkg; then
        export BOOTSTRAP_CMAKE=cmake
        echo "cmake: using published package bootstrap"
    else
        ensure_bootstrap_llvm
        export BOOTSTRAP_CMAKE=$(/workspace/scripts/bootstrap-cmake.sh)
        "$BOOTSTRAP_CMAKE" --version >/dev/null 2>&1 || {
            echo "FATAL: bootstrap cmake is unusable"
            exit 1
        }
        echo "cmake: using local bootstrap binary at $BOOTSTRAP_CMAKE"
    fi
elif ! cmake --version >/dev/null 2>&1; then
    if command -v apk >/dev/null 2>&1; then
        broken_cmake=$(command -v cmake 2>/dev/null || true)
        if [ -n "$broken_cmake" ] && [ -e "$broken_cmake" ]; then
            mv "$broken_cmake" "${broken_cmake}.broken" 2>/dev/null || true
        fi
        apk add --no-cache cmake >/dev/null
        cmake --version >/dev/null 2>&1 || {
            echo "FATAL: bootstrap cmake is still unusable"
            exit 1
        }
        echo "cmake: installed temporary bootstrap copy from Alpine packages"
    fi
fi

failures=0

package_timeout() {
    case "$1" in
        # LLVM-family from-source builds. Full default target sets are much
        # larger than the old host-target-only builds, and local hedge builders
        # may intentionally run long. Keep the timeout out of the way.
        llvm|libllvm|clang|lld|llvm-extra|llvm22|libllvm22|clang22|lld22|llvm22-extra|libcxx22) echo 43200 ;;
        # nodejs: v8 compile at -j2 (memory-safe under GitHub runners)
        # is ~100 min, plus configure + install + jpkg packaging. Give
        # it 2h to keep margin for the longest torque-generated v8
        # files which can sit on a single core for many minutes each.
        nodejs) echo 7200 ;;
        # python3: optimized PGO/LTO builds run multiple compile/link
        # passes, and local low-memory builders cap jmake parallelism.
        python3) echo 10800 ;;
        *) echo 3600 ;;
    esac
}

install_local_jpkg() {
    # Extract a jpkg file directly into / — needed when a build dep
    # was rebuilt earlier in this same CI run and therefore isn't
    # yet in the release INDEX. jpkg install only accepts package
    # names via INDEX, so we replicate its tail half here.
    # Format (packages/jpkg/src/pkg.h): 8B magic + 4B LE header_len
    # + TOML header + zstd-compressed tar payload.
    local f="$1"
    local hdr_len skip
    hdr_len=$(od -An -v -tu4 -N4 -j8 "$f" | tr -d ' ')
    skip=$((12 + hdr_len))
    # bsdtar (libarchive) tolerates forward-reference symlinks in the
    # archive (e.g. libcxx's `include/c++/v1/print` -> `__format/print.h`
    # where the target appears later in the stream).  Toybox tar refuses
    # those as "bad symlink" and aborts with `set -e`, which broke the
    # harfbuzz build (libcxx local-cache extraction step) on 2026-05-16.
    # Without pipefail only the extractor's status counts, and it exits 0
    # on an empty stream or one cut at a member boundary. Test the whole
    # compressed payload first so a short or corrupt package stops the
    # build instead of leaving a partial tree behind.
    if ! tail -c +$((skip + 1)) "$f" | zstd -tq; then
        echo "ERROR: $f: payload is truncated or corrupt" >&2
        exit 1
    fi
    tail -c +$((skip + 1)) "$f" | zstd -dc | bsdtar xpf - -C /
}

ensure_matching_libllvm() {
    # clang and lld are thin: the optimiser and code generator live in
    # libLLVM.so, which the libllvm package ships. A recipe that names
    # clang (or lld) but not libllvm would otherwise run a freshly built
    # clang on top of whatever libLLVM the builder image carries, and a
    # compiler fix would not take effect until the image is rebuilt. So
    # when the newest locally available libllvm is not the one in place,
    # extract it before the other dependencies (never an older one).
    cand=$(latest_cached_jpkg libllvm aarch64)
    [ -n "$cand" ] && [ -f "$cand" ] || return 0
    cand_ver=$(basename "$cand")
    cand_ver=${cand_ver#libllvm-}
    cand_ver=${cand_ver%-aarch64.jpkg}
    # Name and content: a package rebuilt under the same name differs.
    cand_id="$(basename "$cand") $(sha256sum < "$cand" | cut -d' ' -f1)"
    stamp=/var/cache/.ci-libllvm-package
    have_up=$(llvm-config --version 2>/dev/null || true)
    # In place: this function extracted exactly this file, and nothing has
    # replaced the library since (llvm-config ships with it).
    if [ -f "$stamp" ] && [ "$(cat "$stamp")" = "$cand_id" ] &&
       [ "$have_up" = "${cand_ver%-r[0-9]*}" ]; then
        return 0
    fi
    # What is installed: jpkg's record (the image's package or the last
    # jpkg install; raw extraction does not update it), else the package
    # this function extracted last, whichever matches llvm-config.
    have=$(sed -n 's/^version = "\(.*\)"/\1/p' \
        /var/db/jpkg/installed/libllvm/metadata.toml 2>/dev/null | sed -n '1p')
    have_src=jpkg
    if [ -z "$have" ] || [ "${have%-r[0-9]*}" != "$have_up" ]; then
        have=
        if [ -f "$stamp" ]; then
            s_ver=$(sed -n '1s/ .*//p' "$stamp")
            s_ver=${s_ver#libllvm-}
            s_ver=${s_ver%-aarch64.jpkg}
            if [ -n "$s_ver" ] && [ "${s_ver%-r[0-9]*}" = "$have_up" ]; then
                have=$s_ver
                have_src=stamp
            fi
        fi
    fi
    if [ -n "$have" ]; then
        have_key=$(jpkg_version_key "$have")
        cand_key=$(jpkg_version_key "$cand_ver")
        if [ "$have_key" = "$cand_key" ] && [ "$have_src" = jpkg ]; then
            # The same package version, installed by jpkg.
            return 0
        fi
        newest=$(printf '%s\n%s\n' "$have_key" "$cand_key" | sort -V | tail -n 1)
        if [ "$have_key" != "$cand_key" ] && [ "$newest" = "$have_key" ]; then
            echo "=== libLLVM: keeping installed $have (newest local package is $cand_ver) ==="
            return 0
        fi
    fi
    echo "=== Ensuring libLLVM matches clang: extracting local $(basename "$cand") (installed: ${have:-unknown}, llvm-config: ${have_up:-none}) ==="
    rm -f "$stamp"
    install_local_jpkg "$cand"
    printf '%s\n' "$cand_id" > "$stamp"
}

install_target_build_deps() {
    recipe_dir="$1"
    deps_line=$(awk '
        $0 == "[depends]" { in_dep = 1; next }
        /^\[/ { if (in_dep) exit }
        in_dep && $1 == "build" { print; exit }
    ' "$recipe_dir/recipe.toml")

    [ -z "$deps_line" ] && return 0

    deps=$(printf '%s\n' "$deps_line" |
        sed -E 's/.*\[(.*)\].*/\1/' |
        sed 's/"//g' |
        sed 's/,/ /g')

    case " $deps " in
        *" libllvm "*) : ;;
        *" clang "*|*" clang++ "*|*" lld "*|*" ld.lld "*) ensure_matching_libllvm ;;
    esac

    for dep in $deps; do
        [ -n "$dep" ] || continue
        # Clear the known-broken byacc symlink loop baked into the builder
        # image (byacc -> yacc -> byacc, neither resolves to a real file)
        # before dep-check so we actually reinstall byacc from the package.
        if [ "$dep" = "byacc" ] && [ -L /bin/yacc ] && [ ! -e /bin/yacc ]; then
            echo "byacc: clearing stale symlink loop from builder image"
            rm -f /bin/yacc /bin/byacc
        fi
        # Library packages — always install via jpkg, even if a
        # namesake binary is on PATH (Alpine's xz/bzip2/zstd/curl
        # satisfy `command -v` but don't put headers at /include).
        # python3 build failed 2026-04-20 run 24687524373 on
        # `lzma.h not found` because Alpine's xz short-circuited
        # the install of the jonerix xz jpkg (which ships
        # /include/lzma.h). Recognise these by name so they
        # always get jpkg-installed.
        #
        # libllvm/clang/lld are also force-installed: the builder image
        # ships an older monolithic LLVM whose /lib/cmake/{llvm,clang,lld}
        # configs reference static archives the monolithic recipe
        # deleted. find_package(Clang) inside llvm-extra's lldb
        # sub-build then aborts with "imported target clangBasic
        # references missing /lib/libclangBasic.a". Force-installing
        # the freshly-built jpkgs overlays the correct configs.
        case "$dep" in
            xz|bzip2|zstd|zlib|lz4|ncurses|pcre2|libffi|sqlite|\
            libressl-libs|libressl|libcurl|libarchive|libevent|libcxx|nloxide|curl|expat|\
            jonerix-headers|libllvm|clang|lld|go)
                is_library_pkg=1
                ;;
            *)
                is_library_pkg=0
                ;;
        esac

        if [ "$is_library_pkg" = 0 ] && command -v "$dep" >/dev/null 2>&1; then
            continue
        fi

        # go is force-installed too: every Go binary links the toolchain's
        # standard library, so a build must use the packaged Go, never the
        # older one a builder image happens to carry. The old tree is
        # removed first because a newer Go drops source files that an
        # extraction over the old /lib/go would leave behind and compile in.
        # A stamp records which go package was put there after such a clean
        # removal, so a persistent build root does not unpack the same
        # toolchain again for every Go package.
        if [ "$dep" = go ]; then
            go_pkg=$(latest_cached_jpkg go aarch64)
            go_stamp=/var/cache/.ci-go-package
            go_id=
            if [ -n "$go_pkg" ]; then
                # Name and content: a rebuilt package keeps its file name.
                go_id="$(basename "$go_pkg") $(sha256sum < "$go_pkg" | cut -d' ' -f1)"
            fi
            go_want=
            if [ -n "$go_pkg" ]; then
                go_want=$(basename "$go_pkg")
                go_want=${go_want#go-}
                go_want="go${go_want%-aarch64.jpkg}"
                go_want=${go_want%%-r[0-9]*}
            fi
            # Skip only when this exact package was installed by this code
            # and /lib/go still holds that release.
            if [ -n "$go_id" ] && [ -f "$go_stamp" ] &&
               [ "$(cat "$go_stamp")" = "$go_id" ] &&
               [ -x /lib/go/bin/go ] &&
               [ "$(sed -n '1p' /lib/go/VERSION 2>/dev/null)" = "$go_want" ]; then
                continue
            fi
            rm -rf /lib/go
            rm -f "$go_stamp"
            if [ -n "$go_pkg" ]; then
                echo "=== Ensuring build dependency: go — clean install of $(basename "$go_pkg") ==="
                install_local_jpkg "$go_pkg"
                go_have=$(sed -n '1p' /lib/go/VERSION 2>/dev/null || true)
                if [ "$go_have" != "$go_want" ] || [ ! -x /lib/go/bin/go ]; then
                    echo "ERROR: /lib/go holds '${go_have:-nothing}' after installing $(basename "$go_pkg") (expected $go_want)" >&2
                    exit 1
                fi
                printf '%s\n' "$go_id" > "$go_stamp"
                continue
            fi
        fi

        dep_pkg="$dep"
        case "$dep" in
            # LLVM-family dep aliases. Post-split (commit 3a428f22), the
            # llvm package is a metapackage of symlinks only. Map the
            # underlying tools to the package that actually ships them.
            clang|clang++)
                dep_pkg=clang
                ;;
            ld.lld)
                dep_pkg=lld
                ;;
            llvm-ar|llvm-ranlib|llvm-nm|llvm-strip|llvm-objcopy|llvm-objdump|llvm-config)
                dep_pkg=libllvm
                ;;
            make)
                dep_pkg=jmake
                ;;
            python)
                dep_pkg=python3
                ;;
            rust)
                # Bootstrap images can carry an older rustc with its own
                # libc.a. Refresh the signed packages for the jpkg release.
                if [ "${recipe_dir##*/}" = jpkg ]; then
                    if ! sh /workspace/scripts/check-rust-musl.sh; then
                        jpkg install --force musl libressl-libs libressl zlib libnghttp2 libcurl curl ca-certificates rust
                        sh /workspace/scripts/check-rust-musl.sh || exit 1
                    fi
                    continue
                fi
                command -v cargo >/dev/null 2>&1 && continue
                ;;
            jonerix-headers)
                # header-only package, no binary to check
                dep_pkg=jonerix-headers
                ;;
        esac

        # Prefer a just-built jpkg over whatever is in INDEX. Uploads
        # to the release happen at end-of-job, so a dep rebuilt earlier
        # in the same run isn't yet indexed; a plain `jpkg install
        # --force <name>` would pull the stale released version (run
        # 24682739978: nloxide-r3 built, but wpa_supplicant got r2 and
        # failed). `jpkg install` only takes package names, so for
        # local-cache hits we extract the jpkg directly via
        # install_local_jpkg.
        #
        # Search BOTH /var/cache/jpkg AND /var/cache/jpkg-published.
        # jpkg's `update` step purges /var/cache/jpkg entries whose
        # sha256 doesn't match the freshly-fetched INDEX — which
        # destroys our rebuild outputs every iteration of the
        # build-llvm-chain workflow (run 25620792347: chain libllvm/
        # clang/lld disappeared between steps because they were
        # uploaded but INDEX wasn't yet regenerated). The chain
        # workflow mirrors freshly-built jpkgs to /var/cache/jpkg-
        # published which is read-only from jpkg's perspective —
        # safe from the purge.
        # Pin the glob to -aarch64.jpkg: build-llvm-chain.yml downloads
        # ALL release assets into /var/cache/jpkg-published, including
        # the x86_64 variants. Without the arch suffix the glob hits both
        # arches and `sort -V | tail -1` picks x86_64 lexicographically
        # ('a' < 'x'), so an aarch64 chain extracts an x86_64 libc++.so
        # and aarch64 musl chokes with 'unsupported relocation type 7'
        # (= R_X86_64_JUMP_SLOT). See chain run 25622994033 aarch64.
        # Pick the highest-sorting version; sort -V so r10 > r2.
        local_pkg=$(latest_cached_jpkg "$dep_pkg" aarch64)
        if [ -n "$local_pkg" ] && [ -f "$local_pkg" ]; then
            echo "=== Ensuring build dependency: ${dep_pkg} (for ${dep}) — extracting local $(basename "$local_pkg") ==="
            install_local_jpkg "$local_pkg"
        elif { [ "$dep_pkg" = clang ] || [ "$dep_pkg" = lld ]; } &&
             command -v "$dep" >/dev/null 2>&1; then
            # Bootstrap path: when neither /var/cache/jpkg nor jpkg-
            # published has clang/lld for this arch (fresh-start cold
            # builds), use the builder image's clang/lld. The chain
            # itself produces the first jpkg; from the clang step onward
            # /var/cache/jpkg/clang-*-aarch64.jpkg exists and the
            # local_pkg branch wins. See x86_64 sibling for full notes.
            echo "=== Bootstrap: using builder's $dep ($(command -v "$dep")) — no published $dep_pkg-*-aarch64.jpkg yet ==="
        else
            echo "=== Ensuring build dependency: ${dep_pkg} (for ${dep}) ==="
            jpkg install --force "$dep_pkg"
        fi
    done
}

build_one() {
    recipe="$1"
    pkg_dir="$(dirname "$recipe")"
    pkg_name="$(basename "$pkg_dir")"
    pkg_ver=$(grep "^version" "${pkg_dir}/recipe.toml" | head -1 | sed 's/.*= *"\(.*\)"/\1/')

    # Arch gate: a recipe can pin itself to one arch via
    #   [package]
    #   arch = "aarch64"
    # which jpkg already honors at packaging time. Skip the build
    # entirely when the pinned arch doesn't match this runner —
    # otherwise hardware-specific recipes (jonerix-raspi5-fixups'
    # aarch64 inline asm, etc.) fail at compile on the wrong arch.
    pkg_arch=$(grep "^arch" "${pkg_dir}/recipe.toml" | head -1 \
        | sed 's/.*= *"\(.*\)"/\1/')
    if [ -n "$pkg_arch" ] && [ "$pkg_arch" != "aarch64" ]; then
        echo "=== Skipping ${pkg_name}-${pkg_ver} (arch=${pkg_arch}, runner=aarch64) ==="
        return 0
    fi

    # License gate: GPL recipes are kept in-tree purely for header
    # reference (Linux kernel UAPI) and build-system documentation.
    # jpkg's own license gate blocks them; running `jpkg build` just
    # to hit that block pollutes CI logs with a spurious `FAILED:`
    # line. Skip here with a clear message instead.
    pkg_license=$(grep "^license" "${pkg_dir}/recipe.toml" | head -1 \
        | sed 's/.*= *"\(.*\)"/\1/')
    case "$pkg_license" in
        GPL-*|LGPL-*|AGPL-*)
            echo "=== Skipping ${pkg_name}-${pkg_ver} (license=${pkg_license}, blocked by permissive-only policy; in-tree for headers/reference only) ==="
            return 0
            ;;
    esac

    # Operational skip list — packages whose off-CI-built jpkg works
    # fine and whose CI rebuild is expensive (nodejs' v8 takes 20-30
    # min) or flaky. Accepts any published version of the package,
    # not just the recipe's current version. Bypass via
    # `REBUILD_INPUT=true` or a single-package `PKG_INPUT` dispatch.
    if [ "${REBUILD_INPUT:-false}" != "true" ] && [ -z "$PKG_INPUT" ]; then
        case "$pkg_name" in
            nodejs|rust|llvm)
                if ls /var/cache/jpkg-published/${pkg_name}-*-aarch64.jpkg >/dev/null 2>&1; then
                    echo "=== Skipping ${pkg_name} (NO_CI_REBUILD — existing jpkg works fine) ==="
                    return 0
                fi
                ;;
        esac
    fi

    expected="/var/cache/jpkg-published/${pkg_name}-${pkg_ver}-aarch64.jpkg"
    legacy="/var/cache/jpkg-published/${pkg_name}-${pkg_ver}.jpkg"

    if [ "${REBUILD_INPUT:-false}" != "true" ] && { [ -f "$expected" ] || [ -f "$legacy" ]; }; then
        echo "=== Skipping ${pkg_name}-${pkg_ver} (already published) ==="
        return 0
    fi

    # Install the recipe's declared build deps BEFORE invoking jpkg
    # build. Without this, packages that need header-only deps like
    # jonerix-headers (Linux UAPI), nloxide (netlink C headers), or
    # libressl (TLS headers) fail mid-compile with missing-header
    # errors. The single-package `PKG_INPUT` branch below already
    # calls install_target_build_deps; the full-run loop did not,
    # which is why every full publish-packages run since at least
    # 2026-04-20 lost nodejs, wpa_supplicant, hostapd, dhcpcd, and
    # friends to this pattern.
    install_target_build_deps "$pkg_dir"
    aarch64_o3_workaround

    echo "=== Building ${pkg_name} ==="
    if [ -n "${JPKG_SIGN_KEY:-}" ] && [ -r "$JPKG_SIGN_KEY" ]; then
        _sign_args="--sign-key $JPKG_SIGN_KEY"
    else
        _sign_args=""
    fi
    # shellcheck disable=SC2086
    if ! timeout "$(package_timeout "$pkg_name")" jpkg build "${pkg_dir}" --build-jpkg --output /var/cache/jpkg ${_sign_args}; then
        echo "FAILED: ${pkg_name}"
        failures=$((failures + 1))
    fi
}

if [ -n "$PKG_INPUT" ]; then
    recipe_dir=""
    for d in core develop extra; do
      [ -f "/workspace/packages/$d/${PKG_INPUT}/recipe.toml" ] && recipe_dir="/workspace/packages/$d/${PKG_INPUT}" && break
    done
    [ -z "$recipe_dir" ] && { echo "ERROR: no recipe for ${PKG_INPUT} in packages/{core,develop,extra}"; exit 1; }

    # Arch gate — single-package path mirrors build_one()'s check.
    # See the x86_64 sibling for the full rationale (raspi5-fixups
    # 1.6.28 incident).
    pkg_arch=$(grep "^arch" "${recipe_dir}/recipe.toml" | head -1 \
        | sed 's/.*= *"\(.*\)"/\1/')
    if [ -n "$pkg_arch" ] && [ "$pkg_arch" != "aarch64" ]; then
        echo "=== Skipping ${PKG_INPUT} (arch=${pkg_arch}, runner=aarch64) ==="
        exit 0
    fi

    install_target_build_deps "$recipe_dir"
    aarch64_o3_workaround
    pkg_ver=$(grep "^version" "${recipe_dir}/recipe.toml" | head -1 | sed 's/.*= *"\(.*\)"/\1/')
    expected="/var/cache/jpkg-published/${PKG_INPUT}-${pkg_ver}-aarch64.jpkg"
    legacy="/var/cache/jpkg-published/${PKG_INPUT}-${pkg_ver}.jpkg"
    if [ "${REBUILD_INPUT:-false}" != "true" ] && { [ -f "$expected" ] || [ -f "$legacy" ]; }; then
        echo "=== Skipping ${PKG_INPUT}-${pkg_ver} (already published) ==="
    else
        [ "${REBUILD_INPUT:-false}" = "true" ] && echo "=== Rebuilding ${PKG_INPUT} ===" || echo "=== Building ${PKG_INPUT} ==="
        if [ -n "${JPKG_SIGN_KEY:-}" ] && [ -r "$JPKG_SIGN_KEY" ]; then
            _sign_args="--sign-key $JPKG_SIGN_KEY"
        else
            _sign_args=""
        fi
        # shellcheck disable=SC2086
        if ! timeout "$(package_timeout "$PKG_INPUT")" jpkg build "${recipe_dir}" --build-jpkg --output /var/cache/jpkg ${_sign_args}; then
            echo "FAILED: ${PKG_INPUT}"
            failures=$((failures + 1))
        fi
    fi
else
    # Walk packages in build-order.txt's dependency order, then any
    # unlisted recipes after.  Needed because plain alphabetical iteration
    # over core/develop/extra means a core/* recipe with an extra/*
    # build-dep (e.g. core/curl wants extra/libnghttp2) hits
    # install_target_build_deps before the dep has been built into
    # /var/cache/jpkg/, and INDEX may not have it either if it's a brand
    # new recipe.  Mirror ci-full-bootstrap.sh's build-order strategy.
    ORDER_FILE=$(mktemp)
    awk '/^[[:space:]]*#/ {next} /^[[:space:]]*$/ {next} {print}' \
        /workspace/scripts/build-order.txt > "$ORDER_FILE"

    RECIPE_MAP=$(mktemp)
    for r in /workspace/packages/*/*/recipe.toml; do
        [ -f "$r" ] || continue
        name=$(awk -F'"' '/^name *= *"/ {print $2; exit}' "$r")
        [ -n "$name" ] || continue
        printf '%s\t%s\n' "$name" "$r" >> "$RECIPE_MAP"
    done

    # Append every recipe NOT already in build-order so the tail still
    # gets covered.  build-order has ~50 names; the repo has ~95 recipes.
    while IFS=$(printf '\t') read -r name _; do
        grep -qxF "$name" "$ORDER_FILE" && continue
        echo "$name" >> "$ORDER_FILE"
    done < "$RECIPE_MAP"

    while IFS= read -r name; do
        [ -n "$name" ] || continue
        recipe=$(awk -F'\t' -v n="$name" '$1 == n {print $2; exit}' "$RECIPE_MAP")
        [ -f "$recipe" ] || continue
        build_one "$recipe"
    done < "$ORDER_FILE"

    rm -f "$ORDER_FILE" "$RECIPE_MAP"
fi

# Keep generated artifacts readable by the host user when /var/cache/jpkg is
# a Linux bind mount owned by container root.
chmod a+r /var/cache/jpkg/*.jpkg /var/cache/jpkg/*.sig 2>/dev/null || true

echo "Built/cached packages (aarch64):"
ls -lh /var/cache/jpkg/*.jpkg 2>/dev/null || echo "(none)"

[ "$failures" -eq 0 ]
