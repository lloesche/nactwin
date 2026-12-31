#!/bin/sh
# Builds OpenH264's decoder (1 thread, scalar C++, no NEON, no exceptions/RTTI, no libstdc++)
# plus our C shim and tiny C++ runtime into <out dir>/libopenh264dec.a (with <out dir>/LICENSE)
# for the guest's ARMv7 soft-float EGLIBC 2.11 userland using the pinned Zig from nac-fetch.
#
#   build.sh <vendor dir> <work dir> <out dir>
set -eu

VENDOR=$(realpath "$1")
WORK=$(mkdir -p "$2" && realpath "$2")
OUT=$(mkdir -p "$3" && realpath "$3")
HERE=$(cd "$(dirname "$0")" && pwd)

COMPAT="$HERE/../../soft-gpu/mesa/eglibc-2.11-compat.h"
OH_ARCHIVE="$VENDOR/openh264.tar.gz"
ZIG_ARCHIVE="$VENDOR/zig.tar.xz"

test -f "$OH_ARCHIVE" || { echo "build.sh: missing $OH_ARCHIVE (run make fetch-soft-vpu)" >&2; exit 1; }
test -f "$ZIG_ARCHIVE" || { echo "build.sh: missing $ZIG_ARCHIVE (run make fetch-mesa)" >&2; exit 1; }

unpack() { # name archive
    src="$WORK/src"
    mkdir -p "$src"
    stamp=$(sha256sum <"$2")
    [ "$(cat "$src/$1.unpacked" 2>/dev/null)" = "$stamp" ] && return
    rm -rf "$src/$1" "$src/$1.unpacking" "$src/$1.unpacked"
    mkdir -p "$src/$1.unpacking/$1"
    tar xf "$2" -C "$src/$1.unpacking/$1" --strip-components=1
    mv "$src/$1.unpacking/$1" "$src/$1"
    rmdir "$src/$1.unpacking"
    printf '%s\n' "$stamp" >"$src/$1.unpacked"
}

unpack zig "$ZIG_ARCHIVE"
unpack openh264 "$OH_ARCHIVE"

ZIG="$WORK/src/zig/zig"
SRC="$WORK/src/openh264"

STAMP_FILE="$OUT/.openh264-stamp"
WANT_STAMP=$(cat "$WORK/src/openh264.unpacked" "$WORK/src/zig.unpacked" \
    "$HERE/shim.cpp" "$HERE/cxx_rt.c" "$COMPAT" "$0" | sha256sum | awk '{print $1}')
if [ -f "$OUT/libopenh264dec.a" ] && [ -f "$OUT/LICENSE" ] \
    && [ "$(cat "$STAMP_FILE" 2>/dev/null || true)" = "$WANT_STAMP" ]; then
    exit 0
fi

OBJ="$WORK/obj"
rm -rf "$OBJ"
mkdir -p "$OBJ"

# Force-include eglibc-2.11-compat.h so glibc 2.11 symbol versions match the firmware's libc.
CXXFLAGS="-target arm-linux-gnueabi.2.11 -mcpu=cortex_a9 -O2 -fPIC -fno-strict-aliasing -fno-exceptions -fno-rtti -fno-unwind-tables -fno-asynchronous-unwind-tables -include $COMPAT -I$SRC/codec/api/wels -I$SRC/codec/common/inc -I$SRC/codec/decoder/core/inc -I$SRC/codec/decoder/plus/inc"
CFLAGS="-target arm-linux-gnueabi.2.11 -mcpu=cortex_a9 -O2 -fPIC -fno-strict-aliasing -fno-unwind-tables -fno-asynchronous-unwind-tables -include $COMPAT"

SOURCES="
$SRC/codec/common/src/WelsTaskThread.cpp
$SRC/codec/common/src/WelsThread.cpp
$SRC/codec/common/src/WelsThreadLib.cpp
$SRC/codec/common/src/WelsThreadPool.cpp
$SRC/codec/common/src/common_tables.cpp
$SRC/codec/common/src/copy_mb.cpp
$SRC/codec/common/src/cpu.cpp
$SRC/codec/common/src/crt_util_safe_x.cpp
$SRC/codec/common/src/deblocking_common.cpp
$SRC/codec/common/src/expand_pic.cpp
$SRC/codec/common/src/intra_pred_common.cpp
$SRC/codec/common/src/mc.cpp
$SRC/codec/common/src/memory_align.cpp
$SRC/codec/common/src/sad_common.cpp
$SRC/codec/common/src/utils.cpp
$SRC/codec/common/src/welsCodecTrace.cpp
$SRC/codec/decoder/core/src/au_parser.cpp
$SRC/codec/decoder/core/src/bit_stream.cpp
$SRC/codec/decoder/core/src/cabac_decoder.cpp
$SRC/codec/decoder/core/src/deblocking.cpp
$SRC/codec/decoder/core/src/decode_mb_aux.cpp
$SRC/codec/decoder/core/src/decode_slice.cpp
$SRC/codec/decoder/core/src/decoder.cpp
$SRC/codec/decoder/core/src/decoder_core.cpp
$SRC/codec/decoder/core/src/decoder_data_tables.cpp
$SRC/codec/decoder/core/src/error_concealment.cpp
$SRC/codec/decoder/core/src/fmo.cpp
$SRC/codec/decoder/core/src/get_intra_predictor.cpp
$SRC/codec/decoder/core/src/manage_dec_ref.cpp
$SRC/codec/decoder/core/src/memmgr_nal_unit.cpp
$SRC/codec/decoder/core/src/mv_pred.cpp
$SRC/codec/decoder/core/src/parse_mb_syn_cabac.cpp
$SRC/codec/decoder/core/src/parse_mb_syn_cavlc.cpp
$SRC/codec/decoder/core/src/pic_queue.cpp
$SRC/codec/decoder/core/src/rec_mb.cpp
$SRC/codec/decoder/core/src/wels_decoder_thread.cpp
$SRC/codec/decoder/plus/src/welsDecoderExt.cpp
$HERE/shim.cpp
"

# Parallel compile bounded to 4 jobs; track every PID so any failure aborts the build.
pids=""
n=0
wait_all() {
    for pid in $pids; do
        wait "$pid"
    done
    pids=""
    n=0
}

for f in $SOURCES; do
    base=$(basename "$f" .cpp)
    "$ZIG" c++ $CXXFLAGS -c "$f" -o "$OBJ/$base.o" &
    pids="$pids $!"
    n=$((n + 1))
    if [ "$n" -ge 4 ]; then
        wait_all
    fi
done
"$ZIG" cc $CFLAGS -c "$HERE/cxx_rt.c" -o "$OBJ/cxx_rt.o" &
pids="$pids $!"
wait_all

rm -f "$OUT/libopenh264dec.a.partial"
"$ZIG" ar rcs "$OUT/libopenh264dec.a.partial" "$OBJ"/*.o
mv "$OUT/libopenh264dec.a.partial" "$OUT/libopenh264dec.a"
cp "$SRC/LICENSE" "$OUT/LICENSE"
printf '%s\n' "$WANT_STAMP" >"$STAMP_FILE"
