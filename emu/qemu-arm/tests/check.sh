#!/bin/sh
set -eu
[ "$#" -eq 3 ] || {
    echo "usage: check.sh <patched QEMU source> <qemu-arm> <x86 kernel headers dir>" >&2
    exit 2
}
tests=$(dirname "$0")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
for probe in arm fanotify netfilter memory tbflush; do
    arm-linux-gnu-gcc -O2 -Wall -Werror -fno-stack-protector \
        -nostdlib -static -ffreestanding "$tests/$probe.c" -o "$tmp/$probe"
done
for probe in arm fanotify netfilter memory; do
    "$2" -B 0 "$tmp/$probe"
done
# Force repeated buffer-overflow flushes and confirm translated code still runs.
"$2" -B 0 -tb-size 1 -d trace:tb_gen_code_buffer_overflow -D "$tmp/flush.log" "$tmp/tbflush"
grep -q tb_gen_code_buffer_overflow "$tmp/flush.log"
ln -s "$(realpath "$3/include/drm")" "$tmp/libdrm"
mkdir "$tmp/qemu"
touch "$tmp/qemu/lockable.h"
cc -I"$tmp" -O2 -Wall -Werror -I"$1/linux-user" "$tests/host.c" -o "$tmp/host"
"$tmp/host" > "$tmp/lvds"
python3 "$tests/commands.py" < "$tmp/lvds"
