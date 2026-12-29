#!/usr/bin/env bash
# Compiles pdfTeX to WebAssembly: `$OUT/pdftex.wasm` and `$OUT/pdftex-exnref.wasm`.
#
# Needs Ubuntu 24.04 with `deb-src` enabled, the packages listed in README.md, and `emcc` on PATH.
# The sources come from Ubuntu, so they match the TeX Live packages that `pack.py` collects.
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
WORK=${WORK:-/tmp/pdftex-wasm}
OUT=${OUT:-$WORK/out}
JOBS=${JOBS:-$(nproc)}
SRC=$WORK/src
NATIVE=$WORK/native
OBJ=$WORK/obj
GEN=$WORK/gen
mkdir -p "$SRC" "$NATIVE" "$OBJ" "$GEN" "$OUT"

# --- Sources ---------------------------------------------------------------------------------

cd "$SRC"
for package in texlive-bin libpng1.6 zlib; do
    [ -d "$package" ] && continue
    ls "${package}"_*.dsc >/dev/null 2>&1 ||
        apt-get source --download-only -o APT::Sandbox::User=root "$package"
    dpkg-source --no-check -x "${package}"_*.dsc "$package"
done
TL=$SRC/texlive-bin
W2C=$TL/texk/web2c

# --- Native build, which translates the WEB sources to C ----------------------------------------

if [ ! -f "$NATIVE/texk/web2c/pdftex-pool.c" ]; then
    cd "$NATIVE"
    disabled=(tex etex mf mflua mfluajit mp pmp upmp ptex eptex uptex euptex aleph hitex xetex
        luatex luahbtex luajittex luajithbtex web-progs)
    chmod +x "$TL/configure"
    "$TL/configure" -C --disable-all-pkgs --enable-web2c --enable-pdftex --enable-synctex \
        --disable-native-texlive-build --disable-shared --without-x \
        "${disabled[@]/#/--disable-}" --with-system-libpng --with-system-zlib >configure.out 2>&1
    make -j"$JOBS" >make.out 2>&1
fi

# --- Generated C, adapted to 32 bits and to the hooks in host.c ----------------------------------

N=$NATIVE/texk/web2c
mkdir -p "$GEN"/{w2c,kpathsea,lib}
cp "$N"/{pdftex0.c,pdftexini.c,pdftex-pool.c,pdftexd.h,pdftexcoerce.h} "$GEN"
for header in "$N/w2c/c-auto.h:w2c" "$NATIVE/texk/kpathsea/c-auto.h:kpathsea"; do
    sed -E 's/^(#define SIZEOF_(LONG|VOID_P)) 8/\1 4/; s/^#define HAVE_(GETWD|MKTEMP) 1//' \
        "${header%%:*}" >"$GEN/${header##*:}/$(basename "${header%%:*}")"
done
cp "$NATIVE"/texk/kpathsea/{paths.h,kpathsea.h} "$GEN/kpathsea"
cp "$W2C/lib/texmfmp.c" "$GEN/lib"
cp "$W2C/pdftexdir/writet3.c" "$GEN"
python3 -I "$HERE/hooks.py" "$GEN"

# --- Compile -------------------------------------------------------------------------------------

cp "$SRC/libpng1.6/scripts/pnglibconf.h.prebuilt" "$GEN/pnglibconf.h"
# `long` and `int` have the same size here, which the generated C relies on in one place.
COMMON="-O2 -msimd128 -w -Wno-incompatible-pointer-types -DNDEBUG -sSUPPORT_LONGJMP=wasm -ffunction-sections -fdata-sections"
XPDF=$TL/libs/xpdf/xpdf-src
XPDF_INC="-DPDF_PARSER_ONLY -I$NATIVE/libs/xpdf -I$XPDF -I$XPDF/goo -I$XPDF/fofi -I$XPDF/splash
    -I$XPDF/xpdf"
TEX_INC="-DHAVE_CONFIG_H -I$GEN -I$GEN/w2c -I$W2C -I$TL/texk -I$W2C/pdftexdir -I$W2C/libmd5
    -I$W2C/synctexdir -I$SRC/zlib -I$SRC/libpng1.6"
SYNCTEX='-D__SyncTeX__ -DSYNCTEX_ENGINE_H="synctex-pdftex.h"'

JOB_LIST=$WORK/jobs
: >"$JOB_LIST"
# add GROUP FLAGS FILE...
add() {
    local group=$1 flags=$2 file compiler
    shift 2
    mkdir -p "$OBJ/$group"
    for file in "$@"; do
        compiler=emcc
        [[ $file == *.cpp || $file == *.cc ]] && compiler="em++ -std=c++17"
        local object="$OBJ/$group/$(basename "${file%.*}").o"
        [ "$object" -nt "$file" ] && [ "$object" -nt "$HERE/build-engine.sh" ] && continue
        # Unquoted on purpose: these hold several words each.
        printf '%q ' $compiler $COMMON $flags -c "$file" -o "$object" >>"$JOB_LIST"
        echo >>"$JOB_LIST"
    done
}

add zlib "-DHAVE_UNISTD_H -DHAVE_STDARG_H" "$SRC"/zlib/{adler32,compress,crc32,deflate,gzclose,gzlib,gzread,gzwrite,infback,inffast,inflate,inftrees,trees,uncompr,zutil}.c
add png "-DPNG_INTEL_SSE_OPT=0 -DPNG_ARM_NEON_OPT=0 -I$GEN -I$SRC/zlib" "$SRC"/libpng1.6/png{,error,get,mem,pread,read,rio,rtran,rutil,set,trans,wio,write,wtran,wutil}.c
# The same files as in the native library, with the program's PDF parser only.
sources=$(sed -n 's/^\t@XPDF_TREE@\/\([a-zA-Z0-9/]*\.cc\).*/\1/p' "$TL/libs/xpdf/Makefile.am")
add xpdf "$XPDF_INC" $(printf "$XPDF/%s " $sources)
kpathsea=$(sed -n '/^libkpathsea_la_SOURCES = /,/[^\\]$/p' "$TL/texk/kpathsea/Makefile.am" | grep -o '[a-z0-9-]*\.c')
add kpathsea "-DHAVE_CONFIG_H -DMAKE_KPSE_DLL=0 -I$GEN -I$GEN/kpathsea -I$TL/texk -I$TL/texk/kpathsea" \
    $(printf "$TL/texk/kpathsea/%s " $kpathsea getopt.c getopt1.c xfseeko.c xftello.c)
add web2c "$TEX_INC" "$W2C"/lib/{basechsuffix,chartostring,coredump,eofeoln,fprintreal,input2int,inputint,main,openclose,printversion,setupvar,uexit,usage,version,zround}.c
add pdftex "$TEX_INC $XPDF_INC $SYNCTEX -DHLX_PDFTEX" "$GEN"/{pdftex0,pdftexini,pdftex-pool,writet3}.c \
    "$W2C/pdftexdir/pdftexextra.c" "$W2C/synctexdir/synctex.c" "$W2C/libmd5/md5.c" \
    "$W2C"/pdftexdir/{avl,avlstuff,epdf,mapfile,pkin,subfont,tounicode,utils,vfpacket,writeenc,writefont,writeimg,writejbig2,writejpg,writepng,writet1,writettf,writezip}.c \
    "$W2C/pdftexdir/pdftoepdf.cc" "$HERE/../xetex-wasm/src/host.c" "$HERE/src/pages.c"

if [ -s "$JOB_LIST" ]; then
    echo "compiling $(wc -l <"$JOB_LIST") files"
    xargs -P "$JOBS" -d '\n' -n 1 bash -c 'eval "$1" || { echo "FAILED: $1" >&2; exit 1; }' _ \
        <"$JOB_LIST"
fi

# --- Link ----------------------------------------------------------------------------------------

libraries=()
for group in web2c kpathsea xpdf png zlib; do
    emar rcs "$OBJ/$group.a" "$OBJ/$group"/*.o
    libraries+=("$OBJ/$group.a")
done
em++ -O2 -msimd128 -sSUPPORT_LONGJMP=wasm -sSTANDALONE_WASM -sERROR_ON_UNDEFINED_SYMBOLS=1 \
    -sALLOW_MEMORY_GROWTH=1 -sSTACK_SIZE=4MB -sMAXIMUM_MEMORY=2GB -Wl,--gc-sections \
    "$OBJ"/pdftex/*.o "${libraries[@]}" -o "$OUT/pdftex.wasm"

# As for XeTeX: Wasmtime only takes the final form of WebAssembly exceptions.
"$(em-config BINARYEN_ROOT)/bin/wasm-opt" --enable-simd --enable-bulk-memory \
    --enable-bulk-memory-opt --enable-nontrapping-float-to-int --enable-sign-ext \
    --enable-mutable-globals --enable-exception-handling --enable-reference-types \
    --enable-multivalue --translate-to-exnref "$OUT/pdftex.wasm" -o "$OUT/pdftex-exnref.wasm"
ls -l "$OUT"/*.wasm
