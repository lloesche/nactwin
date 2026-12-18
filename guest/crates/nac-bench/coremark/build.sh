#!/bin/sh
# Fetches the pinned EEMBC CoreMark release listed in ./source, verifies its SHA-256 and that the
# six upstream benchmark files match coremark.md5 unmodified, and compiles libcoremark.a for ARMv7
# soft-float musl (armv7-unknown-linux-musleabi) using clang with -ffreestanding.
#
#   build.sh [work dir]
#
# Default work dir: <repo>/data/bench/coremark. Override compiler/archiver with CC / AR.
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../../../.." && pwd)
WORK=$(mkdir -p "${1:-$REPO/data/bench/coremark}" && cd "${1:-$REPO/data/bench/coremark}" && pwd)

case "$WORK" in /|"${HOME:-/}"|"$REPO"|"$HERE"|"$HERE"/*)
    echo "build.sh: unsafe work dir $WORK" >&2
    exit 2
    ;;
esac

read -r URL SHA256 <"$HERE/source"
ARCHIVE="$WORK/coremark-$SHA256.tar.gz"
SRC="$WORK/src"

if [ ! -f "$ARCHIVE" ] || ! echo "$SHA256  $ARCHIVE" | sha256sum -c --status -; then
    curl -sSfL "$URL" -o "$ARCHIVE.part"
    echo "$SHA256  $ARCHIVE.part" | sha256sum -c --quiet -
    mv "$ARCHIVE.part" "$ARCHIVE"
fi

# Unpack into a temporary staging dir so an interrupted unpack never leaves a partial tree.
if [ "$(cat "$WORK/unpacked.sha256" 2>/dev/null)" != "$SHA256" ] || [ ! -f "$SRC/core_main.c" ]; then
    rm -rf "$SRC" "$WORK/unpacking" "$WORK/unpacked.sha256"
    mkdir -p "$WORK/unpacking"
    tar xzf "$ARCHIVE" -C "$WORK/unpacking" --strip-components=1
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
