#!/bin/sh
# Unpacks the EEMBC CoreMark release <vendor dir>/coremark.tar.gz (fetched and checked by
# nac-fetch, which `make bench` runs), verifies that the six upstream benchmark files match
# coremark.md5 unmodified, and compiles libcoremark.a for ARMv7 soft-float musl
# (armv7-unknown-linux-musleabi) using clang with -ffreestanding.
#
#   build.sh <vendor dir> <work dir>
#
# Override compiler/archiver with CC / AR.
set -eu

[ $# -eq 2 ] || { echo "usage: build.sh <vendor dir> <work dir>" >&2; exit 2; }
ARCHIVE=$(cd "$1" && pwd)/coremark.tar.gz
HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../../../.." && pwd)
WORK=$(mkdir -p "$2" && cd "$2" && pwd)

case "$WORK" in /|"${HOME:-/}"|"$REPO"|"$HERE"|"$HERE"/*)
    echo "build.sh: unsafe work dir $WORK" >&2
    exit 2
    ;;
esac

SRC="$WORK/src"
SHA256=$(sha256sum <"$ARCHIVE")

# Unpack into a temporary staging dir so an interrupted unpack never leaves a partial tree.
if [ "$(cat "$WORK/unpacked.sha256" 2>/dev/null)" != "$SHA256" ] || [ ! -f "$SRC/core_main.c" ]; then
    rm -rf "$SRC" "$WORK/unpacking" "$WORK/unpacked.sha256"
    mkdir -p "$WORK/unpacking"
    # From stdin: MSYS2's tar takes a Windows path (F:/...) for a file on another machine.
    tar xzf - -C "$WORK/unpacking" --strip-components=1 <"$ARCHIVE"
    mv "$WORK/unpacking" "$SRC"
    printf '%s\n' "$SHA256" >"$WORK/unpacked.sha256"
fi

# Verify that the six upstream EEMBC benchmark files are completely unmodified.
(cd "$SRC" && md5sum -c --quiet coremark.md5)

# Locate clang and llvm-ar via CC / AR or PATH (set `export CC := ...` in local.mk when clang is
# outside PATH).
if [ -z "${CC:-}" ]; then
    if command -v clang >/dev/null 2>&1; then
        CC=$(command -v clang)
    else
        echo "build.sh: clang not found on PATH (set CC to a clang supporting armv7-unknown-linux-musleabi)" >&2
        exit 1
    fi
fi

if [ -z "${AR:-}" ]; then
    CC_DIR=$(dirname "$CC")
    if [ -x "$CC_DIR/llvm-ar.exe" ]; then
        AR="$CC_DIR/llvm-ar.exe"
    elif [ -x "$CC_DIR/llvm-ar" ]; then
        AR="$CC_DIR/llvm-ar"
    elif command -v llvm-ar >/dev/null 2>&1; then
        AR=$(command -v llvm-ar)
    else
        echo "build.sh: llvm-ar not found next to CC or on PATH (set AR to llvm-ar)" >&2
        exit 1
    fi
fi

OBJ="$WORK/obj"
rm -rf "$OBJ"
mkdir -p "$OBJ"

# Single flag list shared by the compiler and CoreMark's reported COMPILER_FLAGS string.
COMPILE_FLAGS="-O3 -mcpu=cortex-a9 -mfloat-abi=soft -ffreestanding -fno-unwind-tables -fno-asynchronous-unwind-tables"

compile() {
    # shellcheck disable=SC2086
    "$CC" --target=armv7-unknown-linux-musleabi $COMPILE_FLAGS \
        -I"$HERE" -I"$SRC" -DFLAGS_STR="\"$COMPILE_FLAGS\"" \
        -c "$1" -o "$2"
}

for f in core_list_join.c core_main.c core_matrix.c core_state.c core_util.c; do
    compile "$SRC/$f" "$OBJ/${f%.c}.o"
done
compile "$HERE/core_portme.c" "$OBJ/core_portme.o"

rm -f "$WORK/libcoremark.a.part"
"$AR" rcs "$WORK/libcoremark.a.part" "$OBJ"/*.o
mv "$WORK/libcoremark.a.part" "$WORK/libcoremark.a"
cp "$SRC/LICENSE.md" "$WORK/LICENSE.md"
echo "build.sh: $WORK/libcoremark.a ($("$CC" --version | head -n 1))"
