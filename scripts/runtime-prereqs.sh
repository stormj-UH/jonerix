#!/bin/sh
# Order matters when bootstrapping from an image that still uses LibreSSL 4.0.
# Install its replacement libraries first and retire the old provider last.
runtime_prereqs='onetrueawk jonerix-headers libllvm clang lld llvm libcxx llvm-extra
musl zlib libressl-libs libnghttp2 libcurl curl ca-certificates jonerix-keys
toybox mksh libarchive python3 openntpd unbound rust rustdoc rustfmt libressl'
