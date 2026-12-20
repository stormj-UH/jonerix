#!/bin/sh
set -eu
root=$1
if [ ! -e "$root/dev/urandom" ]; then
    dd if=/dev/urandom of="$root/dev/urandom" bs=4096 count=8 2>/dev/null
fi
echo "Testing programs without LibreSSL 4.0 in ${root##*/}"
run_in_root() { chroot "$root" "$@"; }
run_in_root /bin/jpkg list |grep -E '^(sudo|libarchive|nginx|ruby|hostapd|openntpd|python3|erlang|valkey|unbound|libngtcp2|wpa_supplicant) '
run_in_root /bin/python3 -c 'import ssl,hashlib,sqlite3,sys
print(sys.version,ssl.OPENSSL_VERSION)
assert ssl.OPENSSL_VERSION.startswith("LibreSSL 4.4.1")
stats=ssl.create_default_context().cert_store_stats()
assert stats["x509_ca"] > 0
print(stats)'
run_in_root /bin/ruby -ropenssl -e 'puts OpenSSL::OPENSSL_LIBRARY_VERSION; abort unless OpenSSL::OPENSSL_LIBRARY_VERSION.include?("LibreSSL 4.4.1")'
run_in_root /bin/erl +S 1:1 +A 1 +SDio 1 +SDcpu 1 -noshell -eval 'io:format("~p~n", [crypto:info_lib()]), halt().' > erlang.log 2>&1 || { tail -8 erlang.log; exit 1; }
grep -F 'LibreSSL 4.4.1' erlang.log
run_in_root /bin/bsdtar --version
run_in_root /bin/valkey-server --version
run_in_root /bin/nginx -V 2>&1 |grep -F 'LibreSSL 4.4.1'
run_in_root /bin/unbound -V 2>&1 |grep -F 'LibreSSL 4.4.1'
run_in_root /bin/wpa_supplicant -v
run_in_root /bin/hostapd -v 2>&1 |grep hostapd
run_in_root /bin/sudo -V 2>&1|grep 'Sudo version'
for prog in bin/ntpd bin/ntpctl lib/libngtcp2_crypto_libressl.so.0 bin/sudo bin/hostapd bin/wpa_supplicant bin/valkey-server bin/unbound bin/nginx bin/bsdtar; do
 run_in_root "/lib/ld-musl-$(uname -m).so.1" --list "/$prog" >probe-deps.log
 if grep -E 'lib(crypto[.]so[.]55|ssl[.]so[.]58|tls[.]so[.]31)' probe-deps.log; then exit 1; fi
 case "$prog" in
 bin/sudo) if grep -E 'lib(ssl|crypto|tls)\.so' probe-deps.log; then exit 1; fi ;;
 *) grep -F 'libcrypto.so.57 ' probe-deps.log ;;
 esac
done
echo "PASS all 12 rebuilt programs and libraries on $(uname -m)"
