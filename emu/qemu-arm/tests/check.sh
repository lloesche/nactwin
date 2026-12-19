#!/bin/sh
set -eu
[ "$#" -eq 3 ] || {
    echo "usage: check.sh <patched QEMU source> <qemu-arm> <x86 kernel headers dir>" >&2
    exit 2
}
tests=$(dirname "$0")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
arm-linux-gnu-gcc -O2 -Wall -Werror -fno-stack-protector \
    -nostdlib -static -ffreestanding "$tests/arm.c" -o "$tmp/arm"
"$2" -B 0 "$tmp/arm"
ln -s "$(realpath "$3/include/drm")" "$tmp/libdrm"
mkdir "$tmp/qemu"
touch "$tmp/qemu/lockable.h"
cc -I"$tmp" -O2 -Wall -Werror -I"$1/linux-user" "$tests/host.c" -o "$tmp/host"
"$tmp/host"
