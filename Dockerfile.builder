# jonerix:builder — Development and build image
#
# Starts from jonerix:core, adds compilers, build tools, and languages.
# Interactive shell: zsh (system /bin/sh remains mksh)
#
# Build: docker build -f Dockerfile.builder --tag jonerix:builder .
#
# Usage (build packages from source):
#   docker run --rm -v "$PWD:/workspace" -w /workspace jonerix:builder \
#     -lc 'sh scripts/build-all.sh --output /workspace/.build/pkgs'

ARG CORE_IMAGE=jonerix:core

FROM ${CORE_IMAGE}

COPY scripts/bootstrap-meson.sh /usr/local/bin/bootstrap-meson
COPY scripts/check-rust-musl.sh /usr/local/bin/check-rust-musl
COPY scripts/check-builder-toolchain.sh /usr/local/bin/check-builder-toolchain
COPY scripts/image-slim.sh /usr/local/sbin/image-slim

# Cache-bust: pass CACHEBUST=${{ github.run_id }} in CI to force re-download
ARG CACHEBUST=0

# Install compilers, build tools, and languages via jpkg.
#
# IMPORTANT: the slim step (scripts/image-slim.sh) runs IN THE SAME RUN
# as the install. Docker's overlay filesystem can't shrink a prior
# layer — if the slim ran in its own RUN, it would just ADD a layer
# containing stripped copies of every binary, leaving the originals
# in the install layer. Net effect: image GROWS by ~2 GB. Folding
# install + slim into one RUN collapses both into a single layer so
# strip-in-place actually reduces layer size.
RUN echo "cachebust=$CACHEBUST" && \
    rm -f /var/cache/jpkg/*.jpkg /var/cache/jpkg/INDEX* && \
    chmod 755 /usr/local/bin/check-builder-toolchain && \
    jpkg update && \
    failures=0 && \
    failed='' && \
    for pkg in \
      jpkg llvm llvm-extra rust rustdoc rustfmt rustup go \
      cmake jmake samurai flex bc byacc \
      pkgconf \
      perl python3 nodejs sqlite \
      gitredoxide \
      strace; \
    do \
      echo "Installing: $pkg" && \
      attempts=0 && \
      installed=0 && \
      while [ "$attempts" -lt 3 ]; do \
        if jpkg install --force "$pkg"; then \
          installed=1; \
          break; \
        fi; \
        attempts=$((attempts + 1)); \
        if [ "$attempts" -lt 3 ]; then \
          sleep $((attempts * 10)); \
        fi; \
      done && \
      if [ "$installed" -ne 1 ]; then \
        failures=$((failures + 1)); \
        failed="$failed $pkg"; \
      fi; \
      if [ "$pkg" = jpkg ] && [ "$installed" -eq 1 ]; then \
        jpkg update; \
      fi; \
    done && \
    if [ "$failures" -ne 0 ]; then \
      echo "builder package install failures:$failed"; \
      exit 1; \
    fi && \
    /usr/local/bin/check-builder-toolchain && \
    sh /usr/local/bin/check-rust-musl && \
    /usr/local/bin/bootstrap-meson && \
    sh /usr/local/sbin/image-slim && \
    rm /usr/local/sbin/image-slim

# jpkg 2.2.11 never overwrites a config file it did not record: it keeps it
# and puts the package's copy beside it as *.jpkg-new, or moves it aside as
# *.jpkg-save.  An image build has no admin to merge them, so one appearing
# here means an earlier layer pre-seeds a path a package ships.  Fail rather
# than ship a stale config.  Nothing COPY'd or written after this check
# may overwrite a packaged config file under /etc: it would be kept as a
# local change on every host built from the image, so the package's own
# updates to it would never land.
RUN leftover=$(find / -xdev \( -name '*.jpkg-new' -o -name '*.jpkg-save' \) 2>/dev/null || true); \
    if [ -n "$leftover" ]; then \
      echo "image build: an earlier layer pre-seeds paths packages ship; jpkg left these beside them:" >&2; \
      echo "$leftover" >&2; \
      exit 1; \
    fi

# Fixup: bsdtar sometimes extracts the uutils multicall binary into a
# GNUSparseFile.0/ subdirectory. Move it to the correct path so coreutils
# symlinks (rm, printf, chmod, ln, etc.) work.
RUN if [ -f /bin/GNUSparseFile.0/uutils ] && [ ! -f /bin/uutils ]; then \
      /bin/toybox cp /bin/GNUSparseFile.0/uutils /bin/uutils && \
      /bin/toybox chmod 755 /bin/uutils && \
      /bin/toybox rm -rf /bin/GNUSparseFile.0; \
    fi

# Compiler wrappers and tool symlinks
#
# CLANG_CONFIG_FILE_SYSTEM_DIR is a compile-time CMake option, not a
# runtime env var. jonerix clang is built with it set to /etc/clang, so
# clang-21 loads /etc/clang/<triple>.cfg by default; the clang of the old
# Alpine-based image did not. The wrapper scripts below pass --config
# explicitly as well, which is harmless (the options are simply repeated).  The clang
# package ships /etc/clang/<triple>.cfg with these flags; it is written
# here only when missing, because overwriting a packaged config file would
# make jpkg keep it as a local change on every host built from this image.
RUN TRIPLE=$(/bin/clang-21 -dumpmachine 2>/dev/null || echo "unknown") && \
    mkdir -p /etc/clang && \
    { [ -f "/etc/clang/${TRIPLE}.cfg" ] || \
      printf -- '--rtlib=compiler-rt\n--unwindlib=libunwind\n-fuse-ld=lld\n' \
        > "/etc/clang/${TRIPLE}.cfg"; } && \
    rm -f /bin/clang /bin/clang++ && \
    printf '#!/bin/sh\nexec /bin/clang-21 --config="/etc/clang/%s.cfg" "$@"\n' "$TRIPLE" > /bin/clang && \
    printf '#!/bin/sh\nexec /bin/clang-21 --config="/etc/clang/%s.cfg" --unwindlib=libunwind -stdlib=libc++ -lc++ -lc++abi "$@"\n' "$TRIPLE" > /bin/clang++ && \
    chmod 755 /bin/clang /bin/clang++ && \
    ln -sf clang /bin/cc 2>/dev/null || true && \
    ln -sf clang++ /bin/c++ 2>/dev/null || true && \
    ln -sf ld.lld /bin/ld 2>/dev/null || true && \
    LLVM_BIN=; \
    for d in /lib/llvm*/bin; do [ -d "$d" ] && LLVM_BIN="$d" && break; done; \
    if [ -n "$LLVM_BIN" ]; then \
      for tool in ar nm ranlib strip objcopy objdump readelf; do \
        ln -sf "$LLVM_BIN/llvm-$tool" "/bin/$tool" 2>/dev/null || true; \
        ln -sf "$LLVM_BIN/llvm-$tool" "/bin/llvm-$tool" 2>/dev/null || true; \
      done; \
    fi && \
    ln -sf jmake /bin/make 2>/dev/null || true && \
    ln -sf samu /bin/ninja 2>/dev/null || true && \
    ln -sf python3 /bin/python 2>/dev/null || true && \
    ln -sf flex /bin/lex 2>/dev/null || true && \
    # Linker fixups (provide GCC-compatible names via LLVM libs)
    ln -sf libunwind.so.1 /lib/libgcc_s.so.1 2>/dev/null || true && \
    ln -sf libgcc_s.so.1 /lib/libgcc_s.so 2>/dev/null || true && \
    ln -sf libc++.so.1 /lib/libstdc++.so.6 2>/dev/null || true && \
    ln -sf libstdc++.so.6 /lib/libstdc++.so 2>/dev/null || true && \
    printf '!<arch>\n' > /lib/libssp_nonshared.a 2>/dev/null || true

# byacc supplies /bin/yacc and a /bin/byacc link to it. Validate both
# names after the alias setup so replacing the real binary breaks the build.
RUN /bin/yacc -V && /bin/byacc -V

WORKDIR /root
ENTRYPOINT ["/bin/zsh"]
CMD ["-l"]
