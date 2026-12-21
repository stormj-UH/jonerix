#!/bin/sh
set -eu
a=$(uname -m)
for n in onetrueawk ncurses libevent libnghttp3 libpng icu lua jq zsh tmux fastfetch limine btop openrsync getent tzdata rustup;do
 jpkg-local install /out/"$a"/"$n"-[0-9]*-"$a".jpkg --allow-unsigned
done
cd /tmp
test "$(lua -e 'print(7*6)')" = 42
test "$(printf '{"hello":[3,4,5]}'|jq '.hello|add')" = 12
test "$(zsh -f -c 'print $((6*7))')" = 42
test "$(getent passwd root|cut -d: -f3)" = 0
infocmp xterm-256color > /tmp/xterm
infocmp foot >/tmp/foot
infocmp foot-direct >/tmp/foot-dir
tmux -V
export TERM=xterm-256color SHELL=/bin/sh
tmux -L jon-test -f /dev/null new-session -d -s demo 'sleep 30'
tmux -L jon-test has-session -t demo
tmux -L jon-test kill-server
fastfetch --version
limine --version
btop -v
rustup --version
test -s /share/zoneinfo/America/Los_Angeles
mkdir src dest
echo hello >src/one
openrsync -r src/ dest/
cmp src/one dest/one
cat >libraries.c <<'C'
#include <event2/event.h>
#include <nghttp3/nghttp3.h>
#include <png.h>
#include <unicode/ustring.h>
#include <stdio.h>
static void tick(int fd, short events, void *p){*(int *)p=1;}
int main(void) {
 struct event_base *base=event_base_new(); if(!base)return 1;
 struct timeval tv={0,1};int fired=0;
 if(event_base_once(base,-1,EV_TIMEOUT,tick,&fired,&tv))return 2;
 event_base_dispatch(base);event_base_free(base);if(!fired)return 3;
 if(!nghttp3_version(0))return 4;
 png_structp png=png_create_read_struct(PNG_LIBPNG_VER_STRING,0,0,0);if(!png)return 5;
 png_destroy_read_struct(&png,NULL,NULL);
 UChar str[4];UErrorCode e=U_ZERO_ERROR;int32_t len=0;
 u_strFromUTF8(str,4,&len,"\xc3\xa9",-1,&e);
 if(U_FAILURE(e)||len!=1||str[0]!=0xe9)return 6;
 printf("%s %s %s\n",nghttp3_version(0)->version_str,event_get_version(),png_get_libpng_ver(NULL));return 0;
}
C
clang libraries.c -o libs -levent -lnghttp3 -lpng -licuuc
./libs
echo "PASS shells, jq, getent, terminfo, tmux, tools, rsync, libevent, nghttp3, PNG, ICU $a"
