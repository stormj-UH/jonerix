#!/bin/sh
set -eu
a=$(uname -m)
add(){
 for d do
    set -- /out/"$a"/"$d"-[0-9]*-"$a".jpkg
    [ -s "$1" ] || set -- /pool/"$d"-[0-9]*-"$a".jpkg
    jpkg-local install "$1" --allow-unsigned
 done
}
add libffi expat libpng pixman xkeyboard-config libdrm libudev-zero libevdev mtdev libinput libdisplay-info seatd hwdata-stub wayland wayland-protocols libxkbcommon mesa wlroots cage tinywl
mkdir -p /tmp/runtime
chmod 700 /tmp/runtime
cd /tmp
cat >render.c <<'C'
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define CHECK(ok) if(!(ok)){fprintf(stderr, "failed line %d EGL error %x\n",__LINE__,eglGetError());return 1;}
int main(void) {
 EGLDisplay d=eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA,EGL_DEFAULT_DISPLAY,NULL);
 EGLint maj,min,num;
 CHECK(d!=EGL_NO_DISPLAY);
 CHECK(eglInitialize(d,&maj,&min));
 EGLint attr[]={EGL_SURFACE_TYPE,EGL_PBUFFER_BIT,EGL_RENDERABLE_TYPE,EGL_OPENGL_ES2_BIT,EGL_RED_SIZE,8,EGL_GREEN_SIZE,8,EGL_BLUE_SIZE,8,EGL_NONE};
 EGLConfig c;
 CHECK(eglChooseConfig(d,attr,&c,1,&num)&&num==1);
 EGLint size[]={EGL_WIDTH,16,EGL_HEIGHT,16,EGL_NONE};
 EGLSurface s=eglCreatePbufferSurface(d,c,size);
 CHECK(s!=EGL_NO_SURFACE);
 EGLint ctx[]={EGL_CONTEXT_CLIENT_VERSION,2,EGL_NONE};
 EGLContext g=eglCreateContext(d,c,EGL_NO_CONTEXT,ctx);
 CHECK(g!=EGL_NO_CONTEXT);
 CHECK(eglMakeCurrent(d,s,s,g));
 const char* renderer=(const char*)glGetString(GL_RENDERER);
 CHECK(renderer&&strstr(renderer,"llvmpipe"));
 glClearColor(1,0,0,1);glClear(GL_COLOR_BUFFER_BIT);
 unsigned char b[4]={0};glReadPixels(5,5,1,1,GL_RGBA,GL_UNSIGNED_BYTE,b);
 CHECK(glGetError()==GL_NO_ERROR&&b[0]==255&&b[1]==0&&b[2]==0);
 printf("PASS Mesa EGL %d.%d rendering and readback %s\n",maj,min,renderer);
 eglMakeCurrent(d,EGL_NO_SURFACE,EGL_NO_SURFACE,EGL_NO_CONTEXT);
 eglDestroyContext(d,g);eglDestroySurface(d,s);eglTerminate(d);
 return 0;
}
C
clang render.c -lEGL -lGLESv2 -o render
export XDG_RUNTIME_DIR=/tmp/runtime LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe LP_NUM_THREADS=1
./render
export WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_HEADLESS_OUTPUTS=1 WLR_LIBINPUT_NO_DEVICES=1
tinywl >/tmp/tinylog 2>&1 & tw=$!
i=0
while [ "$i" -lt 30 ] && ! [ -S /tmp/runtime/wayland-0 ];do
 kill -0 "$tw" || { cat /tmp/tinylog;exit 1; }
 sleep 1;i=$((i+1))
done
test -S /tmp/runtime/wayland-0
kill "$tw";wait "$tw" || :
timeout 30 cage -- /bin/sh -c 'test -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" && echo live > /tmp/launched'
grep live /tmp/launched
echo "PASS TinyWL and Cage headless Wayland sockets on $a"
