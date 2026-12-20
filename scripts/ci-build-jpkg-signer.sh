#!/bin/sh
# Build the current Rust jpkg in a jonerix builder container and install it
# on the CI host for release INDEX signing.

set -eu

workspace=${GITHUB_WORKSPACE:-$(pwd)}
signer_image=${SIGNER_IMAGE:-ghcr.io/stormj-uh/jonerix:builder-amd64}
out=${JPKG_SIGNER_OUT:-/tmp/jpkg-signer}

mkdir -p "$out"

docker run --rm --network none --entrypoint /bin/sh \
    -v "$workspace/packages/core/jpkg:/src:ro" \
    -v "$out:/out" \
    -w /src \
    "$signer_image" \
    -c '
        set -eu
        export CARGO_TARGET_DIR=/tmp/target
        triple=$(rustc -vV | sed -n "s/^host: //p")
        RUSTFLAGS="-C strip=symbols -C target-feature=+crt-static" \
            cargo build --release --frozen --offline --target "$triple" --bin jpkg
        install -m 755 "$CARGO_TARGET_DIR/$triple/release/jpkg" /out/jpkg
    '

# Expose the signer to subsequent steps of this job only.
"$out/jpkg" --version
printf '%s\n' "$out" >> "${GITHUB_PATH:?GITHUB_PATH is required}"
