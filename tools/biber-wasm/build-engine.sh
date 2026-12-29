#!/usr/bin/env bash
# Compiles Perl and the C code of the modules that Biber uses to WebAssembly: `$OUT/biber.wasm`.
#
# Needs Ubuntu 24.04 with `deb-src` enabled, the packages listed in README.md, and `emcc` on PATH.
# The sources come from Ubuntu, so they match the Perl modules that `pack-perl.py` collects.
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
WORK=${WORK:-/tmp/biber-wasm}
OUT=${OUT:-$WORK/out}
JOBS=${JOBS:-$(nproc)}
SRC=$WORK/src
NATIVE=$WORK/native
mkdir -p "$SRC" "$OUT"

# --- Sources ---------------------------------------------------------------------------------

cd "$SRC"
for package in perl biber libxml2 sombok libautovivification-perl libclone-perl libdatetime-perl liblist-moreutils-xs-perl libparams-util-perl libparams-validate-perl libsort-key-perl libsub-identify-perl libsub-name-perl libtext-bibtex-perl libtext-csv-xs-perl libunicode-linebreak-perl libvariable-magic-perl libxml-libxml-perl libxstring-perl; do
    [ -d "$package" ] && continue
    ls "${package}"_*.dsc >/dev/null 2>&1 ||
        apt-get source --download-only -o APT::Sandbox::User=root "$package"
    dpkg-source --no-check -x "${package}"_*.dsc "$package"
done

# --- Native build, which makes C code from the modules and notes how to compile it ---------------

if [ ! -x "$NATIVE/perl" ]; then
    rm -rf "$NATIVE" "$WORK/commands"
    cp -r "$SRC/perl" "$NATIVE"
    cat >"$WORK/cc" <<CC
#!/bin/bash
if [[ " \$* " == *" -c "* ]]; then
    { printf '%s\t' "\$PWD"; printf '%q ' "\$@"; echo; } >>"$WORK/commands"
fi
exec gcc "\$@"
CC
    chmod +x "$WORK/cc"
    cd "$NATIVE"
    # Without threads and with all modules in one program.
    prefix=/texmf/perl
    sh Configure -des -Dcc="$WORK/cc" -Uusethreads -Uusedl -Uusedevel \
        -Dman1dir=none -Dman3dir=none -Dprefix=$prefix \
        -Dprivlib=$prefix/lib -Darchlib=$prefix/lib -Dsitelib=$prefix/lib -Dsitearch=$prefix/lib \
        -Dnoextensions='DB_File GDBM_File NDBM_File ODBM_File SDBM_File IPC/SysV threads threads/shared Thread/Queue Sys/Syslog Compress/Raw/Bzip2 Compress/Raw/Zlib Filter/Util/Call Devel/Peek Devel/PPPort' \
        >configure.out 2>&1
    # The module `re` has copies of some functions of Perl.
    make -j"$JOBS" LDFLAGS=-Wl,-z,muldefs CLDFLAGS=-Wl,-z,muldefs all >make.out 2>&1
fi

# --- WebAssembly --------------------------------------------------------------------------------

COMMON="-O2 -msimd128 -w -DNDEBUG -sSUPPORT_LONGJMP=wasm -ffunction-sections -fdata-sections"

XML=$WORK/libxml2
if [ ! -f "$XML/.libs/libxml2.a" ]; then
    rm -rf "$XML"
    cp -r "$SRC/libxml2" "$XML"
    # Older copies of these do not know Emscripten.
    cp /usr/share/misc/config.{sub,guess} "$XML"
    cd "$XML"
    emconfigure ./configure --host=wasm32-unknown-emscripten --disable-shared --without-python \
        --without-threads --without-http --without-ftp --without-zlib --without-lzma \
        --without-icu --without-modules --without-legacy >configure.out 2>&1
    make -j"$JOBS" libxml2.la CFLAGS="$COMMON" >make.out 2>&1
fi

python3 -I "$HERE/compile.py" "$WORK" "$JOBS" "$COMMON"

cd "$WORK"
emcc -O2 -msimd128 -sSUPPORT_LONGJMP=wasm -sSTANDALONE_WASM -sERROR_ON_UNDEFINED_SYMBOLS=1 \
    -sALLOW_MEMORY_GROWTH=1 -sMAXIMUM_MEMORY=2GB -sSTACK_SIZE=8MB -Wl,--gc-sections \
    @"$WORK/objects" "$XML/.libs/libxml2.a" -o "$OUT/biber.wasm"

# Wasmtime only takes the final form of exceptions; see tools/xetex-wasm/build-engine.sh.
"$(em-config BINARYEN_ROOT)/bin/wasm-opt" --enable-simd --enable-bulk-memory \
    --enable-bulk-memory-opt --enable-nontrapping-float-to-int --enable-sign-ext \
    --enable-mutable-globals --enable-exception-handling --enable-reference-types \
    --enable-multivalue --translate-to-exnref \
    "$OUT/biber.wasm" -o "$OUT/biber-exnref.wasm"
ls -l "$OUT"/biber*.wasm
