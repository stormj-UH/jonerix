#!/bin/sh
set -eu
a=$(uname -m)
for d in pixman xkeyboard-config;do jpkg-local install /pool/"$d"-[0-9]*-"$a".jpkg;done
for d in onetrueawk pkgconf samurai expat libffi bzip2 libpng freetype icu harfbuzz fontconfig fcft libxkbcommon wayland ncurses foot;do
    jpkg-local install /out/"$a"/"$d"-[0-9]*-"$a".jpkg --allow-unsigned
done
infocmp foot >/tmp/foot
infocmp foot-direct >/tmp/footdir
pkg-config --modversion fontconfig
fc-list >/tmp/fonts
fc-cache -s
fc-pattern 'Jonerix:weight=bold:slant=italic' > /tmp/pat
grep 'Jonerix' /tmp/pat
grep 'weight: 200' /tmp/pat
grep 'slant: 100' /tmp/pat
foot --version
cat >/tmp/font.c <<'C'
#include <fontconfig/fontconfig.h>
#include <stdio.h>
#include <string.h>
int main(void) {
    int checked = 0;
    const FcObjectType *t;
    t = FcNameGetObjectType(FC_FAMILY); if (!t || t->type != FcTypeString || strcmp(t->object, FC_FAMILY)) { printf("FAIL FAMILY\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_FAMILYLANG); if (!t || t->type != FcTypeString || strcmp(t->object, FC_FAMILYLANG)) { printf("FAIL FAMILYLANG\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_STYLE); if (!t || t->type != FcTypeString || strcmp(t->object, FC_STYLE)) { printf("FAIL STYLE\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_STYLELANG); if (!t || t->type != FcTypeString || strcmp(t->object, FC_STYLELANG)) { printf("FAIL STYLELANG\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_FULLNAME); if (!t || t->type != FcTypeString || strcmp(t->object, FC_FULLNAME)) { printf("FAIL FULLNAME\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_FULLNAMELANG); if (!t || t->type != FcTypeString || strcmp(t->object, FC_FULLNAMELANG)) { printf("FAIL FULLNAMELANG\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_SLANT); if (!t || t->type != FcTypeInteger || strcmp(t->object, FC_SLANT)) { printf("FAIL SLANT\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_WEIGHT); if (!t || t->type != FcTypeRange || strcmp(t->object, FC_WEIGHT)) { printf("FAIL WEIGHT\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_WIDTH); if (!t || t->type != FcTypeRange || strcmp(t->object, FC_WIDTH)) { printf("FAIL WIDTH\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_SIZE); if (!t || t->type != FcTypeRange || strcmp(t->object, FC_SIZE)) { printf("FAIL SIZE\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_ASPECT); if (!t || t->type != FcTypeDouble || strcmp(t->object, FC_ASPECT)) { printf("FAIL ASPECT\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_PIXEL_SIZE); if (!t || t->type != FcTypeDouble || strcmp(t->object, FC_PIXEL_SIZE)) { printf("FAIL PIXEL_SIZE\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_SPACING); if (!t || t->type != FcTypeInteger || strcmp(t->object, FC_SPACING)) { printf("FAIL SPACING\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_FOUNDRY); if (!t || t->type != FcTypeString || strcmp(t->object, FC_FOUNDRY)) { printf("FAIL FOUNDRY\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_ANTIALIAS); if (!t || t->type != FcTypeBool || strcmp(t->object, FC_ANTIALIAS)) { printf("FAIL ANTIALIAS\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_HINT_STYLE); if (!t || t->type != FcTypeInteger || strcmp(t->object, FC_HINT_STYLE)) { printf("FAIL HINT_STYLE\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_HINTING); if (!t || t->type != FcTypeBool || strcmp(t->object, FC_HINTING)) { printf("FAIL HINTING\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_VERTICAL_LAYOUT); if (!t || t->type != FcTypeBool || strcmp(t->object, FC_VERTICAL_LAYOUT)) { printf("FAIL VERTICAL_LAYOUT\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_AUTOHINT); if (!t || t->type != FcTypeBool || strcmp(t->object, FC_AUTOHINT)) { printf("FAIL AUTOHINT\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_GLOBAL_ADVANCE); if (!t || t->type != FcTypeBool || strcmp(t->object, FC_GLOBAL_ADVANCE)) { printf("FAIL GLOBAL_ADVANCE\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_FILE); if (!t || t->type != FcTypeString || strcmp(t->object, FC_FILE)) { printf("FAIL FILE\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_INDEX); if (!t || t->type != FcTypeInteger || strcmp(t->object, FC_INDEX)) { printf("FAIL INDEX\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_RASTERIZER); if (!t || t->type != FcTypeString || strcmp(t->object, FC_RASTERIZER)) { printf("FAIL RASTERIZER\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_OUTLINE); if (!t || t->type != FcTypeBool || strcmp(t->object, FC_OUTLINE)) { printf("FAIL OUTLINE\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_SCALABLE); if (!t || t->type != FcTypeBool || strcmp(t->object, FC_SCALABLE)) { printf("FAIL SCALABLE\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_DPI); if (!t || t->type != FcTypeDouble || strcmp(t->object, FC_DPI)) { printf("FAIL DPI\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_RGBA); if (!t || t->type != FcTypeInteger || strcmp(t->object, FC_RGBA)) { printf("FAIL RGBA\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_SCALE); if (!t || t->type != FcTypeDouble || strcmp(t->object, FC_SCALE)) { printf("FAIL SCALE\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_MINSPACE); if (!t || t->type != FcTypeBool || strcmp(t->object, FC_MINSPACE)) { printf("FAIL MINSPACE\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_CHARWIDTH); if (!t || t->type != FcTypeInteger || strcmp(t->object, FC_CHARWIDTH)) { printf("FAIL CHARWIDTH\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_CHAR_HEIGHT); if (!t || t->type != FcTypeInteger || strcmp(t->object, FC_CHAR_HEIGHT)) { printf("FAIL CHAR_HEIGHT\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_MATRIX); if (!t || t->type != FcTypeMatrix || strcmp(t->object, FC_MATRIX)) { printf("FAIL MATRIX\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_CHARSET); if (!t || t->type != FcTypeCharSet || strcmp(t->object, FC_CHARSET)) { printf("FAIL CHARSET\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_LANG); if (!t || t->type != FcTypeLangSet || strcmp(t->object, FC_LANG)) { printf("FAIL LANG\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_FONTVERSION); if (!t || t->type != FcTypeInteger || strcmp(t->object, FC_FONTVERSION)) { printf("FAIL FONTVERSION\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_CAPABILITY); if (!t || t->type != FcTypeString || strcmp(t->object, FC_CAPABILITY)) { printf("FAIL CAPABILITY\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_FONTFORMAT); if (!t || t->type != FcTypeString || strcmp(t->object, FC_FONTFORMAT)) { printf("FAIL FONTFORMAT\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_EMBOLDEN); if (!t || t->type != FcTypeBool || strcmp(t->object, FC_EMBOLDEN)) { printf("FAIL EMBOLDEN\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_EMBEDDED_BITMAP); if (!t || t->type != FcTypeBool || strcmp(t->object, FC_EMBEDDED_BITMAP)) { printf("FAIL EMBEDDED_BITMAP\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_DECORATIVE); if (!t || t->type != FcTypeBool || strcmp(t->object, FC_DECORATIVE)) { printf("FAIL DECORATIVE\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_LCD_FILTER); if (!t || t->type != FcTypeInteger || strcmp(t->object, FC_LCD_FILTER)) { printf("FAIL LCD_FILTER\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_NAMELANG); if (!t || t->type != FcTypeString || strcmp(t->object, FC_NAMELANG)) { printf("FAIL NAMELANG\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_FONT_FEATURES); if (!t || t->type != FcTypeString || strcmp(t->object, FC_FONT_FEATURES)) { printf("FAIL FONT_FEATURES\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_PRGNAME); if (!t || t->type != FcTypeString || strcmp(t->object, FC_PRGNAME)) { printf("FAIL PRGNAME\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_HASH); if (!t || t->type != FcTypeString || strcmp(t->object, FC_HASH)) { printf("FAIL HASH\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_POSTSCRIPT_NAME); if (!t || t->type != FcTypeString || strcmp(t->object, FC_POSTSCRIPT_NAME)) { printf("FAIL POSTSCRIPT_NAME\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_COLOR); if (!t || t->type != FcTypeBool || strcmp(t->object, FC_COLOR)) { printf("FAIL COLOR\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_SYMBOL); if (!t || t->type != FcTypeBool || strcmp(t->object, FC_SYMBOL)) { printf("FAIL SYMBOL\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_FONT_VARIATIONS); if (!t || t->type != FcTypeString || strcmp(t->object, FC_FONT_VARIATIONS)) { printf("FAIL FONT_VARIATIONS\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_VARIABLE); if (!t || t->type != FcTypeBool || strcmp(t->object, FC_VARIABLE)) { printf("FAIL VARIABLE\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_FONT_HAS_HINT); if (!t || t->type != FcTypeBool || strcmp(t->object, FC_FONT_HAS_HINT)) { printf("FAIL FONT_HAS_HINT\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_ORDER); if (!t || t->type != FcTypeInteger || strcmp(t->object, FC_ORDER)) { printf("FAIL ORDER\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_DESKTOP_NAME); if (!t || t->type != FcTypeString || strcmp(t->object, FC_DESKTOP_NAME)) { printf("FAIL DESKTOP_NAME\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_NAMED_INSTANCE); if (!t || t->type != FcTypeBool || strcmp(t->object, FC_NAMED_INSTANCE)) { printf("FAIL NAMED_INSTANCE\n");return 1; } checked++;
    t = FcNameGetObjectType(FC_FONT_WRAPPER); if (!t || t->type != FcTypeString || strcmp(t->object, FC_FONT_WRAPPER)) { printf("FAIL FONT_WRAPPER\n");return 1; } checked++;
    printf("PASS %d Fontconfig properties\n", checked);
    return checked < 50;
}
C
clang /tmp/font.c $(pkg-config --cflags --libs fontconfig) -o /tmp/font
/tmp/font
printf 'PASS font and terminal probes on %s\n' "$a"
