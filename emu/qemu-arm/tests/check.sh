#!/bin/sh
# Runs the probes on a built qemu-arm. Needs cc, python3 and a compiler for ARM EABI Linux, named
# by $ARM_CC (Fedora: arm-linux-gnu-gcc, the default; Ubuntu: arm-linux-gnueabi-gcc).
set -eu
ARM_CC=${ARM_CC:-arm-linux-gnu-gcc}
[ "$#" -eq 3 ] || {
    echo "usage: check.sh <patched QEMU source> <qemu-arm> <kernel headers dir>" >&2
    exit 2
}
tests=$(dirname "$0")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
interpreter=$2

compile_probe() {
    probe=$1
    shift
    "$ARM_CC" -march=armv7-a -O2 -Wall -Werror -fno-stack-protector \
        -nostdlib -static -ffreestanding "$@" "$tests/$probe.c" -o "$tmp/$probe"
}

# The probes measure memory, so they run with the guest kernel's settings, not the build machine's:
# Linux's default stack limit (QEMU maps a stack of that size), and no transparent huge pages, one
# of which can raise a process's memory by 2 MiB at any time.
ulimit -S -s 8192
without_huge_pages() {
    python3 -c 'import ctypes, os, sys
PR_SET_THP_DISABLE = 41
if ctypes.CDLL(None).prctl(PR_SET_THP_DISABLE, 1, 0, 0, 0):
    sys.exit("check.sh: huge pages cannot be switched off")
os.execv(sys.argv[1], sys.argv[1:])' "$@"
}

# A failing probe's exit code names the check in its source. The other probes still run.
failed=0
run_probe() {
    compile_probe "$@"
    without_huge_pages "$interpreter" -B 0 "$tmp/$1" && return
    echo "check.sh: probe $* failed with exit code $? on $(uname -rm)," \
        "$(getconf PAGESIZE)-byte pages" >&2
    failed=1
}

for probe in arm carplay fanotify netfilter memory proc_statm timers; do
    run_probe "$probe"
done
# The alignment probe deliberately faults a child process in each instruction set.
ulimit -c 0
run_probe alignment -marm
run_probe alignment -mthumb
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
exit "$failed"
