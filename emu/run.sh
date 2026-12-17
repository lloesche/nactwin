#!/bin/bash
# Boot the NAC userland in QEMU.
#   usage: emu/run.sh [extra qemu args]   (Linux; on Windows in WSL — see docs/emulator.md)
#
# Consoles:
#   - system console ttyAMA0 (kernel, systemd, crash reports): attached to stdio when run on a
#     terminal (exit with Ctrl-A x), and always mirrored to $IMG/serial.log;
#   - tool channel hvc0, a root shell nothing else writes to: 127.0.0.1:$SHELL_PORT, used by
#     emu/nacsh.py.
# Disks (PCI slot order = /dev/vdX order): vda rootfs, vdb persist, vdc rwdata.
# The project folder is shared live with the guest at /mnt/host (virtio-9p).
# Display: one virtio-gpu framebuffer holding both NAC outputs side by side (touchscreen at
# x=0, cluster feed at x=800), served over VNC on 127.0.0.1:$VNC_PORT; QMP control socket on
# 127.0.0.1:$QMP_PORT (screenshots: emu/screenshot.py).
set -euo pipefail

REPO=$(cd "$(dirname "$0")/.." && pwd)
WORK=${NACTWIN_WORK:-$HOME/nactwin}
IMG=${IMG:-$WORK/img}
KERNEL=${KERNEL:-$(ls -d "$WORK"/src/linux-6.6.*/arch/arm/boot/zImage 2>/dev/null | sort -V | tail -1)}
SMP=${SMP:-4}
MEM=${MEM:-2048}
SHELL_PORT=${SHELL_PORT:-4444}
QMP_PORT=${QMP_PORT:-4445}
VNC_PORT=${VNC_PORT:-5900}
DISPLAY_SIZE=(1600 480)   # two 800x480 NAC outputs side by side
APPEND=${APPEND:-"console=ttyAMA0 root=/dev/vda rw rootwait init=/sbin/nac-emu-init loglevel=6 printk.devkmsg=on net.ifnames=0 systemd.show_status=0"}

if [ -t 0 ]; then
  CONSOLE=(-chardev "stdio,id=con0,mux=on,signal=off,logfile=$IMG/serial.log" -mon chardev=con0)
else
  CONSOLE=(-chardev "file,id=con0,path=$IMG/serial.log" -monitor none)
fi

DISKS=()
slot=4
for disk in rootfs persist rwdata; do
  DISKS+=(-drive "if=none,id=$disk,format=raw,file=$IMG/$disk.img"
          -device "virtio-blk-pci,drive=$disk,addr=$((slot++))")
done

exec qemu-system-arm \
  -M virt,highmem=off -cpu cortex-a15 -smp "$SMP" -m "$MEM" \
  -kernel "$KERNEL" -append "$APPEND" \
  -display none "${CONSOLE[@]}" -serial chardev:con0 \
  -device "virtio-gpu-pci,xres=${DISPLAY_SIZE[0]},yres=${DISPLAY_SIZE[1]},addr=$((slot + 4))" \
  -vnc "127.0.0.1:$((VNC_PORT - 5900))" \
  -qmp "tcp:127.0.0.1:$QMP_PORT,server=on,wait=off" \
  -chardev "socket,id=shell,host=127.0.0.1,port=$SHELL_PORT,server=on,wait=off" \
  -device virtio-serial-pci,addr=$slot -device virtconsole,chardev=shell \
  "${DISKS[@]}" \
  -netdev user,id=n0 -device virtio-net-pci,netdev=n0,addr=$((slot + 1)) \
  -device virtio-rng-pci,addr=$((slot + 2)) \
  -fsdev "local,id=host,path=$REPO,security_model=none" \
  -device virtio-9p-pci,fsdev=host,mount_tag=host,addr=$((slot + 3)) \
  "$@"
