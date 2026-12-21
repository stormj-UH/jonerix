#!/bin/sh
set -eu
a=$(uname -m)
for d in onetrueawk expat libffi perl ripgrep brash exproxide jonerix-util jcarp lsusb-rs;do
  jpkg-local install /out/"$a"/"$d"-[0-9]*-"$a".jpkg --allow-unsigned
done
cd /tmp
test "$(perl -e 'print $^V')" = v5.40.5
perl -MJSON::PP -MCompress::Zlib -e 'my $s = encode_json({probe=>"abc"}); die unless decode_json(uncompress(compress($s)))->{probe} eq "abc"'
test "$(brash -c 'x=3; printf "%s" "$((x+4))"')" = 7
test "$(exproxide 7 + 4)" = 11
rg --version
printf 'hello\nneedle\n' >file.txt
test "$(rg -n needle file.txt)" = 2:needle
if command -v xz >/dev/null;then
 xz -c file.txt > ./-dash.xz
 rg -z -- needle ./-dash.xz | grep needle
fi
test "$(printf '3+4\n'|bc)" = 7
echo "PASS Perl, JSON, zlib, brash, exproxide, ripgrep and bc $a"
