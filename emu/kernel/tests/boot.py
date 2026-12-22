#!/usr/bin/env python3
"""Boot a guest kernel as far as nac-init, on an emulated CPU.

    boot.py [--arch <arch>] [--qemu <qemu-system-arch>] <kernel image> <nac-init>

Needs neither firmware nor hardware virtualization, so any machine can check a kernel built for
either architecture. The machine's command line names no system to start: nac-init mounts its
filesystems, says so and halts. The machine has what a kernel can get wrong before that: a master
key for the CAAM driver, which complains if it can't read it, and a card with a partition in
the eMMC's controller, which can't reach all of the memory by DMA.
"""
import argparse
import platform
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
from pathlib import Path

TIMEOUT_SECONDS = 180
CPUS = 4
# As the emulator's machines: more than 32-bit DMA reaches.
MEMORY_MIB = 5120
CARD_BYTES = 256 << 20

# QEMU's options and the console of each architecture's board.
BOARDS = {
    "x86_64": (["-M", "q35", "-cpu", "max"], "ttyS0"),
    "aarch64": (["-M", "virt,gic-version=3", "-cpu", "cortex-a76"], "ttyAMA0"),
}

EXPECTED = [
    f"Total of {CPUS} processors activated",
    "Run /init as init process",
    "mmcblk1: p1",
    "nac-init: FATAL: the command line names no start",
]
UNWANTED = ["Kernel panic", "WARNING: ", "swiotlb addr", "caam_blob: no master key"]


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


def partition_table(size: int) -> bytes:
    """An MBR with one Linux partition: reading it is the kernel's first transfer from a card."""
    first = 2048
    entry = struct.pack("<B3sB3sII", 0, b"", 0x83, b"", first, size // 512 - first)
    return bytes(446) + entry + bytes(48) + b"\x55\xaa"


def boot(command: list[str]) -> list[str]:
    """Runs QEMU until all expected lines, an unwanted one or the timeout; returns its output."""
    awaited = set(EXPECTED)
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
                awaited -= {text for text in awaited if text in line}
                if not awaited or any(text in line for text in UNWANTED):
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
        card = Path(scratch, "card.img")
        with card.open("wb") as image:
            image.write(partition_table(CARD_BYTES))
            image.truncate(CARD_BYTES)
        output = boot([
            str(Path(qemu).resolve()), *board, "-accel", "tcg", "-smp", str(CPUS),
            "-m", str(MEMORY_MIB), "-nodefaults", "-display", "none", "-serial", "stdio",
            "-no-reboot",
            "-fw_cfg", f"name=opt/nactwin/caam-otpmk,string={'0' * 32}",
            # In the second controller, as the unit's eMMC. Not QEMU's `emmc`, new in 9.1.
            "-device", "sdhci-pci,id=mmc0", "-device", "sdhci-pci,id=mmc1",
            "-drive", f"if=none,id=card,format=raw,file={card}",
            "-device", "sd-card,drive=card,bus=pcie.0/mmc1/sd-bus",
            "-kernel", str(args.kernel), "-initrd", str(initrd),
            # Bounce buffers for every transfer: which ones need them depends on where the kernel
            # happens to put its data.
            "-append", f"console={console} swiotlb=force",
        ])

    problems = [f"missing: {text}" for text in EXPECTED if not any(text in line for line in output)]
    problems += [f"unwanted: {text}" for text in UNWANTED if any(text in line for line in output)]
    for problem in problems:
        print(f"boot.py: {problem}", file=sys.stderr)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
