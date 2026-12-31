#!/bin/sh
# Opt-in end-to-end B-frame verification: encodes a 30-frame 320x176 High 3.1 clip with B-frames
# (-bf 2), decodes it with both ffmpeg and our ARM libvpu.so.4 (under qemu-arm, strict mode ON),
# and requires bit-identical luma in every picture plus chroma within +/-1 on at most 4 bytes.
#
#   compare-bframes.sh <libvpu.so> <qemu-arm> <rootfs> <work dir>
set -eu

LIBVPU=$(realpath "$1")
QEMU_ARM=$(realpath "$2")
ROOTFS=$(realpath "$3")
WORK=$(mkdir -p "$4" && realpath "$4")
HERE=$(cd "$(dirname "$0")" && pwd)
ZIG="$WORK/src/zig/zig"

FFMPEG=${FFMPEG:-ffmpeg}
test -x "$ZIG" || { echo "compare-bframes.sh: missing pinned Zig at $ZIG (run make soft-vpu first)" >&2; exit 1; }
command -v "$FFMPEG" >/dev/null || { echo "compare-bframes.sh: $FFMPEG not found on PATH" >&2; exit 1; }

TDIR="$WORK/bframe-test"
rm -rf "$TDIR"
mkdir -p "$TDIR"

ffpath() {
    case "$FFMPEG" in
        *.exe) wslpath -w "$1" ;;
        *) printf '%s' "$1" ;;
    esac
}

"$FFMPEG" -y -hide_banner -loglevel error \
    -f lavfi -i testsrc2=size=320x176:rate=25 -t 1.2 \
    -c:v libx264 -profile:v high -level 3.1 -bf 2 -g 15 -pix_fmt yuv420p -f h264 "$(ffpath "$TDIR/clip.h264")"

"$FFMPEG" -y -hide_banner -loglevel error \
    -i "$(ffpath "$TDIR/clip.h264")" -f rawvideo -pix_fmt nv12 "$(ffpath "$TDIR/ref.nv12")"

"$ZIG" cc -target arm-linux-gnueabi.2.11 -mcpu=cortex_a9 -O2 \
    "$HERE/dump_nv12.c" -o "$TDIR/dump_nv12" -ldl

"$QEMU_ARM" -L "$ROOTFS" "$TDIR/dump_nv12" "$LIBVPU" "$TDIR/clip.h264" "$TDIR/vpu.nv12"

ref_sz=$(stat -c %s "$TDIR/ref.nv12")
vpu_sz=$(stat -c %s "$TDIR/vpu.nv12")
test "$ref_sz" = "$vpu_sz" || { echo "compare-bframes.sh: size mismatch ref=$ref_sz vpu=$vpu_sz" >&2; exit 1; }

python3 - "$TDIR/ref.nv12" "$TDIR/vpu.nv12" <<'PY'
import sys
ref = open(sys.argv[1], "rb").read()
vpu = open(sys.argv[2], "rb").read()
w, h = 320, 176
y_sz = w * h
fsz = w * h * 3 // 2
n = len(ref) // fsz
assert n == 30 and len(vpu) == n * fsz, f"unexpected frame count {n}"
uv_diffs = 0
uv_max = 0
exact = 0
for i in range(n):
    ry = ref[i * fsz : i * fsz + y_sz]
    vy = vpu[i * fsz : i * fsz + y_sz]
    assert ry == vy, f"frame {i}: luma differs from ffmpeg"
    ru = ref[i * fsz + y_sz : (i + 1) * fsz]
    vu = vpu[i * fsz + y_sz : (i + 1) * fsz]
    if ru == vu:
        exact += 1
        continue
    for a, b in zip(ru, vu):
        if a != b:
            uv_diffs += 1
            d = abs(a - b)
            if d > uv_max:
                uv_max = d
assert uv_max <= 1 and uv_diffs <= 4, f"chroma mismatch: {uv_diffs} bytes, max_abs={uv_max}"
print(f"compare-bframes.sh: PASS ({n} B-frame pictures: 30/30 luma bit-identical, {exact}/{n} fully identical, {uv_diffs} chroma bytes off by <= {uv_max})")
PY
