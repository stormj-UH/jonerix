#!/bin/sh
# Exercise installed packages without connecting to external services.
set -eu
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
case "$1" in
    jpkg)
        [ "$(jpkg --version)" = "jpkg 2.2.15" ]
        [ "$(jpkg-local --version)" = "jpkg-local 2.2.15" ]
        jpkg verify jpkg jonerix-keys
        mksh -n /bin/jpkg-conform ;;
    go)
        export GOTOOLCHAIN=local GOPROXY=off GOCACHE="$work/cache" CC=clang
        [ "$(go env GOVERSION)" = go1.27.5 ]
        cat >hello.go <<'EOF'
package main

import "fmt"

func main() { fmt.Println("jonerix") }
EOF
        CGO_ENABLED=0 go build -o hello hello.go
        [ "$(./hello)" = jonerix ]
        cat >native.go <<'EOF'
package main

// static int answer(void) { return 42; }
import "C"

import "fmt"

func main() { fmt.Println(C.answer()) }
EOF
        CGO_ENABLED=1 go build -o native native.go
        [ "$(./native)" = 42 ]
        readelf -l native | grep -F "/lib/ld-musl-$(uname -m).so.1"
        go version ;;
    zstd)
        zstd --version 2>&1 | grep -F 1.6.0
        printf 'jonerix compression test\n' >data
        zstd -q -o data.zst data
        zstd -tq data.zst
        zstd -dq -o restored data.zst
        cmp data restored ;;
    sqlite)
        [ "$(sqlite3 --version | cut -d' ' -f1)" = 3.55.0 ]
        sqlite3 test.db "CREATE VIRTUAL TABLE docs USING fts5(text); INSERT INTO docs VALUES('jonerix release');"
        sqlite3 test.db '.backup copy.db'
        [ "$(sqlite3 copy.db "SELECT count(*) FROM docs WHERE docs MATCH 'jonerix'")" = 1 ]
        [ "$(sqlite3 copy.db 'PRAGMA integrity_check')" = ok ]
        python3 -c 'import sqlite3; assert sqlite3.sqlite_version == "3.55.0"; assert sqlite3.connect("copy.db").execute("select text from docs").fetchone()[0] == "jonerix release"' ;;
    nodejs)
        [ "$(node --version)" = v24.24.0 ]
        [ "$(npm --version)" = 11.21.3 ]
        readelf -d /bin/node >needed
        grep -F 'libz.so.1' needed
        if grep -E 'libstdc\+\+|libgcc_s' needed; then exit 1; fi
        node /workspace/scripts/test-runtime-node.mjs ;;
    *) exit 1 ;;
esac
printf 'PASS %s on %s\n' "$1" "$(uname -m)"
