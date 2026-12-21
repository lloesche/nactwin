#!/usr/bin/env python3
"""Boot a guest kernel as far as nac-init, on an emulated CPU.

    boot.py [--arch <arch>] [--qemu <qemu-system-arch>] <kernel image> <nac-init>

Needs neither firmware nor hardware virtualization, so any machine can check a kernel built for
either architecture. The machine has no disks and its command line names no system to start:
nac-init mounts its filesystems, says so and halts, which is where the check ends. It also has a
master key for the CAAM driver, which complains if it can't read it.
"""
import argparse
import platform
import shutil
import subprocess
import sys
import tempfile
import threading
from pathlib import Path

TIMEOUT_SECONDS = 180
CPUS = 4

# QEMU's options and the console of each architecture's board.
BOARDS = {
    "x86_64": (["-M", "q35", "-cpu", "max"], "ttyS0"),
    "aarch64": (["-M", "virt,gic-version=3", "-cpu", "cortex-a76"], "ttyAMA0"),
}

EXPECTED = [
    f"Total of {CPUS} processors activated",
    "Run /init as init process",
    "nac-init: FATAL: the command line names no start",
]
UNWANTED = ["Kernel panic", "caam_blob: no master key"]


def initramfs(init: bytes) -> bytes:
    """A cpio archive (newc) with the program as /init."""

    def entry(name: str, mode: int, data: bytes) -> bytes:
        path = name.encode() + b"\0"
        # Inode, mode, uid, gid, links, mtime, size, two device numbers of two parts each, the
        # name's length, checksum.
        fields = [0, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(path), 0]
        header = b"070701" + b"".join(b"%08x" % field for field in fields) + path
        return header + bytes(-len(header) % 4) + data + bytes(-len(data) % 4)

    return entry("init", 0o100755, init) + entry("TRAILER!!!", 0, b"")


def boot(command: list[str]) -> list[str]:
    """Runs QEMU until the last expected line, an unwanted one or the timeout; returns its output."""
    lines = []
    with subprocess.Popen(
        command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT
    ) as qemu:
        timer = threading.Timer(TIMEOUT_SECONDS, qemu.kill)
        timer.start()
        try:
            for raw in qemu.stdout:
                line = raw.decode(errors="replace").rstrip()
                print(line, flush=True)
                lines.append(line)
                if any(end in line for end in [EXPECTED[-1], *UNWANTED]):
                    break
        finally:
            timer.cancel()
            qemu.kill()
    return lines


def main() -> int:
    host = {"AMD64": "x86_64", "arm64": "aarch64"}.get(platform.machine(), platform.machine())
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--arch", choices=BOARDS, default=host)
    parser.add_argument("--qemu", help="the emulator (default: qemu-system-<arch>)")
    parser.add_argument("kernel", type=Path)
    parser.add_argument("init", type=Path)
    args = parser.parse_args()
    name = args.qemu or f"qemu-system-{args.arch}"
    qemu = shutil.which(name)
    if not qemu:
        parser.error(f"no emulator {name}")

    board, console = BOARDS[args.arch]
    with tempfile.TemporaryDirectory() as scratch:
        initrd = Path(scratch, "initramfs.cpio")
        initrd.write_bytes(initramfs(args.init.read_bytes()))
        output = boot([
            str(Path(qemu).resolve()), *board, "-accel", "tcg", "-smp", str(CPUS),
            "-m", "1024", "-nodefaults", "-display", "none", "-serial", "stdio", "-no-reboot",
            "-fw_cfg", f"name=opt/nactwin/caam-otpmk,string={'0' * 32}",
            "-kernel", str(args.kernel), "-initrd", str(initrd), "-append", f"console={console}",
        ])

    problems = [f"missing: {text}" for text in EXPECTED if not any(text in line for line in output)]
    problems += [f"unwanted: {text}" for text in UNWANTED if any(text in line for line in output)]
    for problem in problems:
        print(f"boot.py: {problem}", file=sys.stderr)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
