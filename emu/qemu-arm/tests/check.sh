#!/bin/sh
set -eu
[ "$#" -eq 3 ] || {
    echo "usage: check.sh <patched QEMU source> <qemu-arm> <x86 kernel headers dir>" >&2
    exit 2
}
tests=$(dirname "$0")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
interpreter=$2

compile_probe() {
    probe=$1
    shift
    arm-linux-gnu-gcc -O2 -Wall -Werror -fno-stack-protector \
        -nostdlib -static -ffreestanding "$@" "$tests/$probe.c" -o "$tmp/$probe"
}

run_probe() {
    compile_probe "$@"
    "$interpreter" -B 0 "$tmp/$1"
}

for probe in arm fanotify netfilter memory proc_statm; do
    run_probe "$probe"
done
# The alignment probe deliberately faults a child process in each instruction set.
ulimit -c 0
run_probe alignment -march=armv7-a -marm
run_probe alignment -march=armv7-a -mthumb
# Force repeated buffer-overflow flushes and confirm translated code still runs.
compile_probe tbflush
"$interpreter" -B 0 -tb-size 1 -d trace:tb_gen_code_buffer_overflow -D "$tmp/flush.log" "$tmp/tbflush"
grep -q tb_gen_code_buffer_overflow "$tmp/flush.log"
ln -s "$(realpath "$3/include/drm")" "$tmp/libdrm"
mkdir "$tmp/qemu"
touch "$tmp/qemu/lockable.h"
cc -I"$tmp" -O2 -Wall -Werror -I"$1/linux-user" "$tests/host.c" -o "$tmp/host"
"$tmp/host" > "$tmp/lvds"
python3 "$tests/commands.py" < "$tmp/lvds"
