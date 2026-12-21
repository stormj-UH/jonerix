#!/bin/sh
set -eu
a=$(uname -m)
for n in onetrueawk pkgconf samurai jonerix-autotools-vendor bsdtar bzip2 expat libffi libyaml lz4 pcre2 xz; do
    set -- /out/"$a"/"$n"-[0-9]*-"$a".jpkg
    [ -s "$1" ]
    jpkg-local install "$1" --allow-unsigned
done
cd /tmp
helper=/share/jonerix/build-aux
[ "$("$helper/config.guess")" = "$a-jonerix-linux-musl" ]
[ "$("$helper/config.sub" "$a-jonerix-linux-musl")" = "$a-jonerix-linux-musl" ]
. /etc/jonerix-config.site
test "$ac_cv_host" = "$a-jonerix-linux-musl"
test "$(pkg-config --version)" = 3.0.11
test "$(pkg-config --modversion libpkgconf)" = 3.0.11
awk -version
printf 'x,"hello, world",5\n' | awk --csv 'NF==3 && $2=="hello, world" && sqrt($3*$3)==5 {ok=1} END{exit !ok}'
cat >build.ninja <<'NINJA'
rule copy
  command = cp $in $out
build copied: copy fixture
NINJA
printf 'Jonerix\n' >fixture
ninja copied
cmp fixture copied
tar -cf fixture.tar fixture
tar -tf fixture.tar |grep '^fixture$'
for program in bzip2 lz4 xz; do
    "$program" -c fixture > compressed
    "$program" -dc <compressed >decoded
    cmp fixture decoded
done
printf '<root a="b"/>' >ok.xml
xmlwf ok.xml
printf '<root>' >bad.xml
if xmlwf bad.xml >/dev/null;then exit 1;fi
cat >base.c <<'C'
#define PCRE2_CODE_UNIT_WIDTH 8
#include <pcre2.h>
#include <yaml.h>
#include <ffi.h>
#include <expat.h>
#include <stdio.h>
#include <string.h>
int main(void) {
   ffi_cif cif;
   if (ffi_prep_cif(&cif,FFI_DEFAULT_ABI,0,&ffi_type_void,NULL)!=FFI_OK) return 1;
   yaml_parser_t parser;
   if (!yaml_parser_initialize(&parser)) return 2;
   yaml_parser_set_input_string(&parser,(const unsigned char *)"key: value",10);
   yaml_document_t doc;
   if(!yaml_parser_load(&parser,&doc))return 3;
   yaml_document_delete(&doc); yaml_parser_delete(&parser);
   int e; PCRE2_SIZE off;
   pcre2_code *code=pcre2_compile((PCRE2_SPTR)"^abc",4,0,&e,&off,NULL);
   if (!code) return 4;
   pcre2_match_data *m=pcre2_match_data_create_from_pattern(code,NULL);
   if (pcre2_match(code,(PCRE2_SPTR)"abc",3,0,0,m,NULL)!=1) return 5;
   pcre2_match_data_free(m); pcre2_code_free(code);
   puts(XML_ExpatVersion());
   return 0;
}
C
flags=$(pkg-config --cflags --libs libpcre2-8 yaml-0.1 libffi expat)
clang base.c -o base $flags
./base
echo "PASS base library calls and command round trips $a"
