#!/usr/bin/env bash
# Compiles LuaHBTeX to WebAssembly: `$OUT/luahbtex.wasm` and `$OUT/luahbtex-exnref.wasm`.
#
# Needs Ubuntu 24.04 with `deb-src` enabled, the packages listed in README.md, and `emcc` on PATH.
# The sources come from Ubuntu, so they match the TeX Live packages that `pack.py` collects.
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
WORK=${WORK:-/tmp/luatex-wasm}
OUT=${OUT:-$WORK/out}
JOBS=${JOBS:-$(nproc)}
SRC=$WORK/src
NATIVE=$WORK/native
OBJ=$WORK/obj
GEN=$WORK/gen
mkdir -p "$SRC" "$NATIVE" "$OBJ" "$GEN" "$OUT"

# --- Sources ---------------------------------------------------------------------------------

cd "$SRC"
for package in texlive-bin graphite2 harfbuzz libpng1.6 zlib zziplib; do
    [ -d "$package" ] && continue
    ls "${package}"_*.dsc >/dev/null 2>&1 ||
        apt-get source --download-only -o APT::Sandbox::User=root "$package"
    dpkg-source --no-check -x "${package}"_*.dsc "$package"
done
TL=$SRC/texlive-bin
W2C=$TL/texk/web2c

# --- Native build, which writes the configuration and lists the files -----------------------------

if [ ! -f "$NATIVE/done" ]; then
    cd "$NATIVE"
    disabled=(tex etex mf mflua mfluajit mp pmp upmp ptex eptex uptex euptex aleph hitex xetex pdftex
        luatex luajittex luajithbtex web-progs)
    chmod +x "$TL/configure"
    "$TL/configure" -C --disable-all-pkgs --enable-web2c --enable-luahbtex --enable-synctex \
        --disable-native-texlive-build --disable-shared --without-x "${disabled[@]/#/--disable-}" \
        --with-system-libpng --with-system-zlib --with-system-harfbuzz --with-system-graphite2 \
        --with-system-zziplib >configure.out 2>&1
    make -j"$JOBS" HARFBUZZ_INCLUDES=-I/usr/include/harfbuzz HARFBUZZ_LIBS=-lharfbuzz \
        GRAPHITE2_LIBS= >make.out 2>&1
    touch done
fi

# --- Changed and generated files -------------------------------------------------------------------

N=$NATIVE/texk/web2c
mkdir -p "$GEN"/{w2c,kpathsea,lua53}
for header in "$N/w2c/c-auto.h:w2c" "$NATIVE/texk/kpathsea/c-auto.h:kpathsea"; do
    sed -E 's/^(#define SIZEOF_(LONG|VOID_P)) 8/\1 4/; s/^#define HAVE_(GETWD|MKTEMP) 1//' \
        "${header%%:*}" >"$GEN/${header##*:}/$(basename "${header%%:*}")"
done
cp "$NATIVE"/texk/kpathsea/{paths.h,kpathsea.h} "$GEN/kpathsea"
cp "$SRC/libpng1.6/scripts/pnglibconf.h.prebuilt" "$GEN/pnglibconf.h"
mkdir -p "$GEN/zzip"
sed -E 's/^(#define ZZIP_SIZEOF_(LONG|SIZE_T)) 8/\1 4/' /usr/include/zzip/_config.h >"$GEN/zzip/_config.h"
LUA=$TL/libs/lua53/lua53-src/src
python3 -I "$HERE/hooks.py" "$W2C" "$LUA" "$GEN"

# --- Compile -------------------------------------------------------------------------------------

# Without NDEBUG: some of its calls to `assert` do work.
COMMON="-O2 -msimd128 -w -Wno-incompatible-pointer-types -Wno-implicit-function-declaration
    -Wno-int-conversion -fno-strict-aliasing -fwrapv -sSUPPORT_LONGJMP=wasm -ffunction-sections -fdata-sections"
PP=$TL/libs/pplib/pplib-src/src
D=$W2C/luatexdir
LUA_INC="-I$GEN -I$GEN/lua53 -I$LUA -DLUA_COMPAT_MODULE -DLUA_COMPAT_5_2 -DLUAI_HASHLIMIT=6 -DLUA_USE_POSIX"
TEX_INC="-DHAVE_CONFIG_H -I$GEN -I$GEN/w2c -I$W2C -I$W2C/w2c -I$TL/texk -I$W2C/libmd5 -I$W2C/synctexdir
    -I$W2C/mplibdir -I$N -I$D -I$D/unilib -I$D/luafontloader/fontforge/inc -I$D/luasocket
    -I$D/luafontloader/fontforge/fontforge -I$PP -I$PP/util -I$TL/libs/pplib -I$SRC/harfbuzz/src
    -I$SRC/zlib -I$SRC/libpng1.6 -I$SRC/zziplib -DpdfTeX -DLUA_FF_LIB=1 -D_NO_PYTHON=1 -DX_DISPLAY_MISSING=1 -DUSE_OUR_MEMORY=1 -DLUATEX_HARFBUZZ_ENABLED
    -DHLX_LUATEX -DZ_HAVE_UNISTD_H $LUA_INC"
SYNCTEX='-D__SyncTeX__ -DSYNCTEX_ENGINE_H="synctex-luatex.h"'

JOB_LIST=$WORK/jobs
: >"$JOB_LIST"
# add GROUP FLAGS FILE...
add() {
    local group=$1 flags=$2 file compiler name
    shift 2
    mkdir -p "$OBJ/$group"
    for file in "$@"; do
        compiler=emcc
        [[ $file == *.cc || $file == *.cpp ]] && compiler="em++ -std=c++17"
        name=${file#"$W2C/"}
        name=${name#"$GEN/"}
        [[ $name == /* ]] && name=$(basename "$name")
        name=${name//\//-}
        local object="$OBJ/$group/${name%.*}.o"
        [ "$object" -nt "$file" ] && [ "$object" -nt "$HERE/build-engine.sh" ] && continue
        # Unquoted on purpose: these hold several words each.
        printf '%q ' $compiler $COMMON $flags -c "$file" -o "$object" >>"$JOB_LIST"
        echo >>"$JOB_LIST"
    done
}

add zlib "-DHAVE_UNISTD_H -DHAVE_STDARG_H" "$SRC"/zlib/{adler32,compress,crc32,deflate,gzclose,gzlib,gzread,gzwrite,infback,inffast,inflate,inftrees,trees,uncompr,zutil}.c
add png "-DPNG_INTEL_SSE_OPT=0 -DPNG_ARM_NEON_OPT=0 -I$GEN -I$SRC/zlib" "$SRC"/libpng1.6/png{,error,get,mem,pread,read,rio,rtran,rutil,set,trans,wio,write,wtran,wutil}.c
add graphite "-DGRAPHITE2_STATIC -DGRAPHITE2_NTRACING -DGRAPHITE2_NFILEFACE -I$SRC/graphite2/include -I$SRC/graphite2/src" \
    $(ls "$SRC"/graphite2/src/*.cpp | grep -v direct_machine)
add harfbuzz "-DHAVE_GRAPHITE2 -DGRAPHITE2_STATIC -DHAVE_OT -DHB_NO_MT -DHB_NO_PRAGMA_GCC_DIAGNOSTIC_ERROR -I$SRC/harfbuzz/src -I$SRC/graphite2/include" \
    "$SRC/harfbuzz/src/harfbuzz.cc"
add zzip "-I$GEN -I$SRC/zziplib -I$SRC/zlib" "$SRC"/zziplib/zzip/{dir,err,file,info,plugin,stat,zip,fetch}.c
add pplib "-I$PP -I$PP/util -I$SRC/zlib -I$TL/libs/pplib" "$PP"/{pparray,ppcrypt,ppdict,ppheap,ppload,ppstream,ppxref}.c "$PP"/util/*.c
kpathsea=$(sed -n '/^libkpathsea_la_SOURCES = /,/[^\\]$/p' "$TL/texk/kpathsea/Makefile.am" | grep -o '[a-z0-9-]*\.c')
add kpathsea "-DHAVE_CONFIG_H -DMAKE_KPSE_DLL=0 -I$GEN -I$GEN/kpathsea -I$TL/texk -I$TL/texk/kpathsea" \
    $(printf "$TL/texk/kpathsea/%s " $kpathsea getopt.c getopt1.c xfseeko.c xftello.c)
add lua "$LUA_INC -I$SRC/zlib" $(ls "$LUA"/*.c | grep -vE '/(lua|luac|lauxlib|lvm|ldo|lstate)\.c$') "$GEN"/lua53/{lauxlib,lvm,ldo,lstate}.c
# The program itself: what the native build compiled, without the parts that WebAssembly cannot have.
sources=$(grep -oE "\`(luatexdir|mplibdir|synctexdir|libmd5)/[A-Za-z0-9_/.-]*\.c" "$NATIVE/make.out" | cut -c2- | sort -u |
    grep -vE '/luaffi/(call|ctype|parser)|luasocket/src/(inet|tcp|udp|select|usocket|luasocket|options|unix[a-z]*|serial|socket)\.c$')
for source in $sources $(cd "$D" && ls lua/{luastuff,luainit}.c utils/utils.c tex/printing.c | sed 's#^#luatexdir/#'); do
    [ -f "$GEN/$source" ] && source=$GEN/$source || source=$W2C/$source
    add luatex "$TEX_INC $SYNCTEX" "$source"
done
add web2c "$TEX_INC" "$W2C"/lib/{basechsuffix,chartostring,coredump,eofeoln,fprintreal,input2int,inputint,main,openclose,printversion,setupvar,uexit,usage,version,zround}.c
add luatex "$TEX_INC" "$N"/{mp,mpmath,mpmathdecimal,mpmathdouble,mpstrings,psout,tfmin}.c \
    "$HERE/../xetex-wasm/src/host.c" "$HERE"/src/{pages,stubs}.c

if [ -s "$JOB_LIST" ]; then
    echo "compiling $(wc -l <"$JOB_LIST") files"
    xargs -P "$JOBS" -d '\n' -n 1 bash -c 'eval "$1" || { echo "FAILED: $1" >&2; exit 1; }' _ \
        <"$JOB_LIST"
fi

# --- Link ----------------------------------------------------------------------------------------

libraries=()
for group in web2c lua kpathsea pplib harfbuzz graphite zzip png zlib; do
    rm -f "$OBJ/$group.a"
    emar rcs "$OBJ/$group.a" "$OBJ/$group"/*.o
    libraries+=("$OBJ/$group.a")
done
em++ -O2 -msimd128 -sSUPPORT_LONGJMP=wasm -sSTANDALONE_WASM -sERROR_ON_UNDEFINED_SYMBOLS=1 \
    -sALLOW_MEMORY_GROWTH=1 -sSTACK_SIZE=4MB -sMAXIMUM_MEMORY=2GB -Wl,--gc-sections \
    "$OBJ"/luatex/*.o "${libraries[@]}" -o "$OUT/luahbtex.wasm"

# As for XeTeX: Wasmtime only takes the final form of WebAssembly exceptions.
"$(em-config BINARYEN_ROOT)/bin/wasm-opt" --enable-simd --enable-bulk-memory \
    --enable-bulk-memory-opt --enable-nontrapping-float-to-int --enable-sign-ext \
    --enable-mutable-globals --enable-exception-handling --enable-reference-types \
    --enable-multivalue --translate-to-exnref "$OUT/luahbtex.wasm" -o "$OUT/luahbtex-exnref.wasm"
ls -l "$OUT"/*.wasm
