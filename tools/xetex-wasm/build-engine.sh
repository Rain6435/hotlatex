#!/usr/bin/env bash
# Compiles XeTeX, BibTeX and MakeIndex to WebAssembly: `$OUT/xetex.wasm`, `$OUT/bibtex.wasm` and
# `$OUT/makeindex.wasm`.
#
# Needs Ubuntu 24.04 with `deb-src` enabled, the packages listed in README.md, and `emcc` on PATH.
# The sources come from Ubuntu, so they match the TeX Live packages that `pack.py` collects.
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
WORK=${WORK:-/tmp/xetex-wasm}
OUT=${OUT:-$WORK/out}
JOBS=${JOBS:-$(nproc)}
SRC=$WORK/src
NATIVE=$WORK/native
OBJ=$WORK/obj
GEN=$WORK/gen
mkdir -p "$SRC" "$NATIVE" "$OBJ" "$GEN" "$OUT"

# --- Sources ---------------------------------------------------------------------------------

cd "$SRC"
for package in texlive-bin icu harfbuzz graphite2 teckit freetype libpng1.6 zlib; do
    [ -d "$package" ] && continue
    ls "${package}"_*.dsc >/dev/null 2>&1 ||
        apt-get source --download-only -o APT::Sandbox::User=root "$package"
    dpkg-source --no-check -x "${package}"_*.dsc "$package"
done
TL=$SRC/texlive-bin
W2C=$TL/texk/web2c

# --- Native build, which translates the WEB sources to C ----------------------------------------

if [ ! -f "$NATIVE/texk/web2c/xetex0.c" ] || [ ! -f "$NATIVE/texk/web2c/bibtex.c" ]; then
    cd "$NATIVE"
    disabled=(tex etex mf mp ptex eptex uptex euptex aleph pdftex luatex luahbtex luajittex
        luajithbtex web-progs)
    system=(icu harfbuzz graphite2 teckit freetype2 libpng zlib zziplib libpaper cairo pixman gmp
        mpfr potrace)
    chmod +x "$TL/configure"
    "$TL/configure" -C --disable-all-pkgs --enable-web2c --enable-xetex --enable-synctex \
        --disable-native-texlive-build --disable-shared --without-x \
        "${disabled[@]/#/--disable-}" "${system[@]/#/--with-system-}" >configure.out 2>&1
    make -j"$JOBS" >make.out 2>&1
    make -C texk/web2c xetex0.c xetex-pool.c bibtex.c >>make.out 2>&1
fi

# --- Generated C, adapted to 32 bits and to the hooks in host.c ----------------------------------

N=$NATIVE/texk/web2c
mkdir -p "$GEN"/{w2c,kpathsea,pplib}
cp "$N"/{xetex0.c,xetexini.c,xetex-pool.c,xetexd.h,xetexcoerce.h,bibtex.c,bibtex.h} "$GEN"
for header in "$N/w2c/c-auto.h:w2c" "$NATIVE/texk/kpathsea/c-auto.h:kpathsea" \
    "$NATIVE/libs/pplib/config.h:pplib"; do
    sed -E 's/^(#define SIZEOF_(LONG|VOID_P)) 8/\1 4/; s/^#define HAVE_(GETWD|MKTEMP) 1//' \
        "${header%%:*}" >"$GEN/${header##*:}/$(basename "${header%%:*}")"
done
cp "$NATIVE"/texk/kpathsea/{paths.h,kpathsea.h} "$GEN/kpathsea"
cp "$W2C"/xetexdir/{XeTeX_ext.c,XeTeXFontMgr_FC.cpp} "$GEN"
python3 -I "$HERE/hooks.py" "$GEN"

# --- ICU data: only what XeTeX can reach ---------------------------------------------------------

# Line breaking (`\XeTeXlinebreaklocale`) and the converters for font names and input encodings.
ICU=$SRC/icu/source
if [ ! -f "$GEN/icudt74l.dat" ]; then
    icupkg -l "$ICU/data/in/icudt74l.dat" | grep -E \
        '^(cnvalias\.icu|brkitr/.*|macos-0_2-10\.2\.cnv|ibm-(5348|5346|5347|5349|5350|5351|5352|5353|5354|912|913|914|915|1089|9447|4909|9448|920|921|923|943|949|1386|1375|5471|954|33722|1363|1373)[^/]*\.cnv|(windows-9(36|49|50)|euc-jp|gb18030|iso-8859)[^/]*\.cnv)$' \
        >"$GEN/icu-items.txt"
    mkdir -p "$GEN/icu-items/brkitr"
    icupkg -x "$GEN/icu-items.txt" -d "$GEN/icu-items" "$ICU/data/in/icudt74l.dat"
    # ICU expects entries whose names start with the name of this file.
    icupkg -tl -s "$GEN/icu-items" -a "$GEN/icu-items.txt" new "$GEN/icudt74l.dat"
fi
cat >"$GEN/icudata.S" <<DATA
.section .rodata.icudt74_dat,"",@
.globl icudt74_dat
.p2align 4
icudt74_dat:
.incbin "$GEN/icudt74l.dat"
.size icudt74_dat, . - icudt74_dat
DATA

# --- Compile -------------------------------------------------------------------------------------

FT=$SRC/freetype
cat >"$GEN/ftmodule.h" <<'MODULES'
FT_USE_MODULE( FT_Driver_ClassRec, tt_driver_class )
FT_USE_MODULE( FT_Driver_ClassRec, t1_driver_class )
FT_USE_MODULE( FT_Driver_ClassRec, cff_driver_class )
FT_USE_MODULE( FT_Module_Class, psaux_module_class )
FT_USE_MODULE( FT_Module_Class, psnames_module_class )
FT_USE_MODULE( FT_Module_Class, pshinter_module_class )
FT_USE_MODULE( FT_Module_Class, sfnt_module_class )
MODULES
mkdir -p "$GEN/teckit"
cp "$SRC"/teckit/source/Public-headers/*.h "$GEN/teckit"
cp "$SRC/libpng1.6/scripts/pnglibconf.h.prebuilt" "$GEN/pnglibconf.h"

COMMON="-O2 -msimd128 -w -DNDEBUG -sSUPPORT_LONGJMP=wasm -ffunction-sections -fdata-sections"
# Emscripten compiles `catch` away by default; an exception ends the program.
CXX_ONLY="-std=c++17"
PP=$TL/libs/pplib/pplib-src/src
LIBS_INC="-I$GEN -I$SRC/harfbuzz/src -I$SRC/graphite2/include -I$FT/include -I$ICU/common
    -I$SRC/zlib -I$SRC/libpng1.6 -I$SRC/teckit/source -I$PP -I$PP/util -I$HERE/src"
TEX_INC="-DHAVE_CONFIG_H -I$GEN -I$GEN/w2c -I$W2C -I$TL/texk -I$W2C/xetexdir -I$W2C/libmd5
    -I$W2C/synctexdir $LIBS_INC"
SYNCTEX='-D__SyncTeX__ -DSYNCTEX_ENGINE_H="synctex-xetex.h"'
FT_FLAGS="-DFT2_BUILD_LIBRARY -DFT_CONFIG_MODULES_H=<ftmodule.h> -I$GEN -I$FT/include -I$SRC/zlib"

JOB_LIST=$WORK/jobs
: >"$JOB_LIST"
# add GROUP FLAGS FILE...
add() {
    local group=$1 flags=$2 file compiler
    shift 2
    mkdir -p "$OBJ/$group"
    for file in "$@"; do
        compiler=emcc
        [[ $file == *.cpp || $file == *.cc ]] && compiler="em++ $CXX_ONLY"
        local object="$OBJ/$group/$(basename "${file%.*}").o"
        [ "$object" -nt "$file" ] && [ "$object" -nt "$HERE/build-engine.sh" ] && continue
        # Unquoted on purpose: these hold several words each.
        printf '%q ' $compiler $COMMON $flags -c "$file" -o "$object" >>"$JOB_LIST"
        echo >>"$JOB_LIST"
    done
}

add zlib "-DHAVE_UNISTD_H" "$SRC"/zlib/{adler32,crc32,deflate,inffast,inflate,inftrees,trees,zutil,compress,uncompr,gzlib,gzread,gzwrite,gzclose}.c
add png "-I$GEN -I$SRC/zlib -DPNG_INTEL_SSE_OPT=0 -DPNG_ARM_NEON_OPT=0" \
    "$SRC"/libpng1.6/png{,error,get,mem,pread,read,rio,rtran,rutil,set,trans,wio,write,wtran,wutil}.c
add freetype "$FT_FLAGS" "$FT"/src/base/ft{base,init,system,bbox,glyph,mm,type1,debug,bitmap}.c \
    "$FT"/src/{truetype/truetype,type1/type1,cff/cff,psaux/psaux,psnames/psnames,pshinter/pshinter,sfnt/sfnt,gzip/ftgzip}.c
add graphite "-DGRAPHITE2_STATIC -DGRAPHITE2_NTRACING -DGRAPHITE2_NFILEFACE -I$SRC/graphite2/include -I$SRC/graphite2/src" \
    $(ls "$SRC"/graphite2/src/*.cpp | grep -v direct_machine)
add harfbuzz "-DHAVE_GRAPHITE2 -DGRAPHITE2_STATIC -DHAVE_OT -DHB_NO_MT -DHB_NO_PRAGMA_GCC_DIAGNOSTIC_ERROR -I$SRC/harfbuzz/src -I$SRC/graphite2/include" \
    "$SRC/harfbuzz/src/harfbuzz.cc"
# HarfBuzz' ICU glue is not part of its single-file build.
add harfbuzz "-DHB_NO_MT -DU_STATIC_IMPLEMENTATION -I$SRC/harfbuzz/src -I$ICU/common" "$SRC/harfbuzz/src/hb-icu.cc"
add teckit "-I$SRC/teckit/source -I$SRC/teckit/source/Public-headers -I$SRC/zlib" "$SRC/teckit/source/Engine.cpp"
add icu "-DU_COMMON_IMPLEMENTATION -DU_STATIC_IMPLEMENTATION -DUCONFIG_NO_SERVICE=1 -DU_ATTRIBUTE_DEPRECATED= -DU_HAVE_MMAP=0 -DU_ENABLE_DYLOAD=0 -I$ICU/common" \
    "$ICU"/common/*.cpp
add icu "" "$GEN/icudata.S"
add pplib "-DHAVE_CONFIG_H -I$GEN/pplib -I$PP -I$PP/util -I$SRC/zlib -I$TL/libs/pplib" "$PP"/{pparray,ppcrypt,ppdict,ppheap,ppload,ppstream,ppxref}.c "$PP"/util/*.c
KPATHSEA=$(sed -n '/^libkpathsea_la_SOURCES = /,/[^\\]$/p' "$TL/texk/kpathsea/Makefile.am" | grep -o '[a-z0-9-]*\.c')
add kpathsea "-DHAVE_CONFIG_H -DMAKE_KPSE_DLL=0 -I$GEN -I$GEN/kpathsea -I$TL/texk -I$TL/texk/kpathsea" \
    $(printf "$TL/texk/kpathsea/%s " $KPATHSEA getopt.c getopt1.c xfseeko.c xftello.c)
add web2c "$TEX_INC" "$W2C"/lib/{basechsuffix,chartostring,coredump,eofeoln,fprintreal,input2int,inputint,main,openclose,printversion,setupvar,uexit,usage,version,zround}.c
add bibtex "$TEX_INC" "$GEN/bibtex.c"
add bibtex "" "$HERE/src/host.c"
add makeindex "-DHAVE_CTYPE_H -DHAVE_STRING_H -DHAVE_STRCHR -DHAVE_STRRCHR -DHAVE_LOCALE_H
    -DHAVE_SETLOCALE -DTEX_LIVE_VERSION=\"2023\" -I$GEN -I$GEN/kpathsea -I$TL/texk" \
    "$TL"/texk/makeindexk/{genind,mkind,qsort,scanid,scanst,sortid}.c
add makeindex "" "$HERE/src/host.c"
add xetex "$TEX_INC $SYNCTEX -DHLX_XETEX" "$GEN"/{xetex0,xetexini,xetex-pool,XeTeX_ext}.c \
    "$W2C/xetexdir/xetexextra.c" "$W2C/synctexdir/synctex.c" "$W2C/libmd5/md5.c" "$HERE/src/host.c" \
    "$W2C"/xetexdir/{XeTeX_pic,trans}.c "$W2C"/xetexdir/image/{bmpimage,jpegimage,mfileio,numbers,pngimage}.c \
    "$GEN/XeTeXFontMgr_FC.cpp" "$W2C"/xetexdir/{XeTeXFontInst,XeTeXFontMgr,XeTeXLayoutInterface,XeTeXOTMath,hz,pdfimage}.cpp \
    "$HERE/src/fontlist.cpp"

if [ -s "$JOB_LIST" ]; then
    echo "compiling $(wc -l <"$JOB_LIST") files"
    xargs -P "$JOBS" -d '\n' -n 1 bash -c 'eval "$1" || { echo "FAILED: $1" >&2; exit 1; }' _ \
        <"$JOB_LIST"
fi

# --- Link ----------------------------------------------------------------------------------------

LINK="-O2 -msimd128 -sSUPPORT_LONGJMP=wasm -sSTANDALONE_WASM -sERROR_ON_UNDEFINED_SYMBOLS=1
    -sALLOW_MEMORY_GROWTH=1 -sSTACK_SIZE=4MB -Wl,--gc-sections"
libraries=()
for group in web2c kpathsea icu harfbuzz graphite freetype teckit png zlib pplib; do
    emar rcs "$OBJ/$group.a" "$OBJ/$group"/*.o
    libraries+=("$OBJ/$group.a")
done
emcc $LINK -sMAXIMUM_MEMORY=512MB "$OBJ"/bibtex/*.o "${libraries[@]:0:2}" -o "$OUT/bibtex.wasm"
emcc $LINK -sMAXIMUM_MEMORY=512MB "$OBJ"/makeindex/*.o "${libraries[1]}" -o "$OUT/makeindex.wasm"
em++ $LINK -sMAXIMUM_MEMORY=2GB "$OBJ"/xetex/*.o "${libraries[@]}" \
    -o "$OUT/xetex.wasm"

# Browsers still differ in which form of exceptions they know, but Wasmtime only takes the final one.
# `--all-features` would add extensions that it refuses.
for engine in xetex bibtex makeindex; do
    "$(em-config BINARYEN_ROOT)/bin/wasm-opt" --enable-simd --enable-bulk-memory \
        --enable-bulk-memory-opt --enable-nontrapping-float-to-int --enable-sign-ext \
        --enable-mutable-globals --enable-exception-handling --enable-reference-types \
        --enable-multivalue --translate-to-exnref \
        "$OUT/$engine.wasm" -o "$OUT/$engine-exnref.wasm"
done
ls -l "$OUT"/*.wasm
