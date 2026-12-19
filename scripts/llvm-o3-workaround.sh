# llvm-o3-workaround.sh: sourced by the aarch64 build scripts
# (ci-build-aarch64.sh, ci-full-bootstrap.sh). Defines aarch64_o3_workaround.
#
# LLVM 21.0 to 21.1.5 miscompiles AArch64 at -O3 (llvm-project #166870,
# fixed in 21.1.6): a late copy-propagation pass deletes `mov wN, wN`,
# which is not a no-op because it clears the upper half of xN. The result
# is silent wrong code; it was found as a buffer overflow in a PNG
# encoder. CMake Release builds, C++ under meson and every LTO link with
# -O3 on its command line are -O3 builds.
#
# The code generator is libLLVM, so its version decides (llvm-config ships
# with it; the clang driver may be newer than the library it loads while a
# new LLVM is being brought up). While it is one of the faulty versions,
# turn that one pass off through the clang config file, which jonerix
# clang loads by default for its triple (CLANG_CONFIG_FILE_SYSTEM_DIR is
# /etc/clang) and the builder image's /bin/clang wrapper passes explicitly.
# Options from a config file never raise "argument unused" warnings, so
# -Werror compile and link checks behave as before. The -Wl form covers
# LTO, where lld generates the code. One known limit: with the -Wl line
# present, `clang -x c-header h.h -o h.pch` without -c fails ("cannot
# specify -o when generating multiple output files"); CMake and meson
# pass -c and are not affected.
#
# The lines sit between a begin and an end marker; only that block is ever
# removed. With a fixed libLLVM the block is taken out again. Call this
# after every dependency step: extracting the clang package rewrites the
# config file.
#
# Exits the build (exit 1) when the config file cannot be rewritten, so a
# failed write can never leave a truncated or half-edited config behind.

aarch64_o3_workaround() {
    _w_cfg="/etc/clang/${CLANG_TRIPLE:-aarch64-jonerix-linux-musl}.cfg"
    [ -f "$_w_cfg" ] || return 0
    _w_begin='# jonerix: begin llvm-project 166870 workaround (LLVM older than 21.1.6)'
    _w_end='# jonerix: end llvm-project 166870 workaround'
    # The first form of this workaround (one marker line and three option
    # lines) is recognised and removed too.
    _w_legacy='# jonerix: llvm-project 166870 workaround (LLVM older than 21.1.6)'
    _w_ver=$(llvm-config --version 2>/dev/null || true)
    if [ -z "$_w_ver" ]; then
        _w_ver=$(clang --version 2>/dev/null | sed -n '1s/.*version \([0-9][0-9.]*\).*/\1/p')
    fi
    case "$_w_ver" in
        21.0.*|21.1.0|21.1.[1-5]|21.1.0-*|21.1.[1-5]-*) _w_faulty=1 ;;
        *) _w_faulty=0 ;;
    esac
    if [ "$_w_faulty" = 0 ] &&
       ! grep -qxF -e "$_w_begin" -e "$_w_legacy" "$_w_cfg"; then
        return 0
    fi
    _w_tmp="$_w_cfg.jonerix-new"
    _w_rc=0
    # This runs before the first cargo build, when the builder has no
    # awk. Preserve unrelated lines, including an unterminated last line.
    _w_skip=0
    _w_left=0
    while IFS= read -r _w_line || [ -n "$_w_line" ]; do
        if [ "$_w_skip" = 1 ]; then
            if [ "$_w_line" = "$_w_end" ]; then _w_skip=0; fi
            continue
        fi
        if [ "$_w_left" -gt 0 ]; then
            case "$_w_line" in
                -mllvm|-aarch64-enable-copy-propagation=false|-Wl,-mllvm,-aarch64-enable-copy-propagation=false)
                    _w_left=$((_w_left - 1))
                    continue ;;
            esac
            _w_left=0
        fi
        case "$_w_line" in
            "$_w_begin")  _w_skip=1 ;;
            "$_w_legacy") _w_left=3 ;;
            *) printf '%s\n' "$_w_line" || { _w_rc=1; break; } ;;
        esac
    done < "$_w_cfg" > "$_w_tmp" || _w_rc=$?
    # An unmatched begin marker would discard the rest of the config.
    if [ "$_w_skip" != 0 ]; then _w_rc=1; fi
    if [ "$_w_rc" = 0 ] && [ "$_w_faulty" = 1 ]; then
        printf '%s\n%s\n%s\n%s\n' "$_w_begin" \
            '-mllvm -aarch64-enable-copy-propagation=false' \
            '-Wl,-mllvm,-aarch64-enable-copy-propagation=false' \
            "$_w_end" >> "$_w_tmp" || _w_rc=$?
    fi
    if [ "$_w_rc" != 0 ] || [ ! -f "$_w_tmp" ]; then
        rm -f "$_w_tmp"
        echo "ERROR: cannot rewrite $_w_cfg for the AArch64 -O3 workaround" >&2
        exit 1
    fi
    if ! cmp -s "$_w_tmp" "$_w_cfg"; then
        # cat keeps the file (and a symlink pointing at it) in place.
        cat "$_w_tmp" > "$_w_cfg" || {
            rm -f "$_w_tmp"
            echo "ERROR: cannot rewrite $_w_cfg for the AArch64 -O3 workaround" >&2
            exit 1
        }
    fi
    rm -f "$_w_tmp"
    if [ "$_w_faulty" = 1 ]; then
        echo "=== libLLVM ${_w_ver}: AArch64 -O3 copy-propagation workaround active ($_w_cfg) ==="
    else
        echo "=== libLLVM ${_w_ver}: AArch64 -O3 workaround removed from $_w_cfg ==="
    fi
}
