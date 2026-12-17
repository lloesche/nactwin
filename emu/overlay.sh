#!/bin/bash
# Emulation overlay: every deviation from the pristine NAC rootfs, applied to a staged copy.
#   usage: sudo emu/overlay.sh <staged-rootfs-dir>
set -euo pipefail
R=${1:?staged rootfs dir}
S=$R/etc/systemd/system

# 1. Boot ordering. early-init starts dbus-daemon before systemd, which then mounts fresh tmpfs
#    over /run and /tmp and hides the bus socket (/run/dbus) and pid file (/tmp). Mount them
#    first; systemd 204 keeps existing mounts. Booted via init=/sbin/nac-emu-init.
cat > "$R/sbin/nac-emu-init" <<'SH'
#!/bin/sh
mountpoint -q /run || mount -t tmpfs -o mode=0755,nosuid,nodev tmpfs /run
mountpoint -q /tmp || mount -t tmpfs -o mode=1777,strictatime tmpfs /tmp
exec /usr/bin/early-init "$@"
SH
chmod 0755 "$R/sbin/nac-emu-init"

# 2. Writable NAND volumes -> virtio disks (built by nac-mkparts):
#    ubi0_17 persistence (/Data/mnt-wt) -> vdb, ubi0_60 rw data (/var, /opt) -> vdc
sed -i 's|/dev/ubi0_17|/dev/vdb|' "$R/usr/bin/early-init.sh"
sed -i 's|/dev/ubi0_60|/dev/vdc|' "$R/usr/bin/early-init-sub1.sh"

# 3. No CAAM-sealed key, so no eCryptfs EFS: public/efs is a plain directory on vdb.
for unit in 'Data-mnt\x2dwt-public-efs.mount' 'Data-mnt\x2dwt-public-efs.service' keyprovider.service; do
  if [ -e "$S/$unit" ] && [ ! -L "$S/$unit" ]; then mv "$S/$unit" "$S/$unit.nac-orig"; fi
  ln -sf /dev/null "$S/$unit"
done

# 4. Debug access, independent of the HMI targets (focussed.target never pulls in getty.target):
#    - a login on the system console ttyAMA0 for humans (root, via the firmware's own "open"
#      passwd variant);
#    - a root shell on the virtio console hvc0, a channel nothing else writes to, for tools
#      (emu/nacsh.py).
ln -sf /etc/passwd-user-access-rights-inactive "$R/etc/passwd"
cat > "$S/nac-emu-console.service" <<'UNIT'
[Unit]
Description=nac-emu login on the system console
DefaultDependencies=no
After=local-fs.target
[Service]
ExecStart=/sbin/agetty -L 115200 ttyAMA0 vt102
Restart=always
[Install]
WantedBy=local-fs.target
UNIT
cat > "$S/nac-emu-shell.service" <<'UNIT'
[Unit]
Description=nac-emu root shell on the tool channel (hvc0)
DefaultDependencies=no
After=local-fs.target
[Service]
ExecStart=/bin/sh
StandardInput=tty-force
StandardOutput=tty
StandardError=tty
TTYPath=/dev/hvc0
Restart=always
[Install]
WantedBy=local-fs.target
UNIT
mkdir -p "$S/local-fs.target.wants"
for unit in nac-emu-console nac-emu-shell; do
  ln -sf "/etc/systemd/system/$unit.service" "$S/local-fs.target.wants/$unit.service"
done

# 5. The project folder, shared live by emu/run.sh over virtio-9p, at /mnt/host: guest builds
#    (target/armv7-unknown-linux-gnueabi/...) are usable without rebuilding the image.
mkdir -p "$R/mnt/host"
cat > "$S/mnt-host.mount" <<'UNIT'
[Unit]
Description=nac-emu project folder from the host
DefaultDependencies=no
[Mount]
What=host
Where=/mnt/host
Type=9p
Options=trans=virtio,version=9p2000.L,msize=262144
[Install]
WantedBy=local-fs.target
UNIT
ln -sf /etc/systemd/system/mnt-host.mount "$S/local-fs.target.wants/mnt-host.mount"

# 6. Display: winston composites in software (our libwlxs-sw-output.so) instead of with the
#    Vivante GPU, into the one virtio-gpu framebuffer that emu/run.sh sets up at 1600x480:
#    output 0 (touchscreen) shows its left half, output 1 (cluster map feed) its right half,
#    side by side in the global compositor space as well.
#    - The plugin is a symlink to the live build on the 9p share: rebuild on the host, then
#      `systemctl restart wayland` in the guest.
#    - The unit waits for /dev/galcore and fails without it; keep only its fbdev permissions.
#    - The unit must start after the share is mounted.
#    - compositor.conf is edited in place: plugin name, a second output on the same fbdev, and
#      a background image from the rootfs (its wallpaper.png is fully transparent, so the
#      welcome screen it is).
ln -sf /mnt/host/target/armv7-unknown-linux-gnueabi/release/libwlxs_sw_output.so \
  "$R/usr/lib/libwlxs-sw-output.so"
WAYLAND_PATCH=$S/wayland.service.d/wayland-patch.conf
sed -i -e '/^ExecStartPost=.*galcore/d' -e '/^#.*galcore/d' \
  -e 's|^ExecStartPre=.*galcore.*|ExecStartPre=/bin/sh -c "/bin/chown root:video /dev/fb0 \&\& /bin/chmod g+rw /dev/fb0"|' \
  "$WAYLAND_PATCH"
grep -q '^Exec.*galcore' "$WAYLAND_PATCH" && { echo "[overlay] galcore still referenced in $WAYLAND_PATCH" >&2; exit 1; }
cat > "$S/wayland.service.d/nac-emu-share.conf" <<'UNIT'
[Unit]
RequiresMountsFor=/mnt/host
UNIT
CONF=$R/etc/wayland/compositor.conf
sed -i -e 's|^\(plugin *=.*\)\bviv-output\b|\1sw-output|' -e 's|^fb *=.*|fb = /dev/fb0, /dev/fb0|' "$CONF"
grep -q '^plugin *=.*sw-output' "$CONF" || { echo "[overlay] no plugin line in $CONF" >&2; exit 1; }
cat >> "$CONF" <<'CONF'

# nac-emu (emu/overlay.sh): both outputs on one framebuffer, side by side
output-0-viewport = 0, 0, 800, 480
output-1-viewport = 800, 0, 800, 480
output-1-origin = 800, 0
output-1-geometry = 160, 90
background = /usr/share/wayland/welcome_CI.png
CONF

# 7. Marker so scripts and services can tell they run emulated.
echo "nac-emu" > "$R/etc/nac-emu"

echo "[overlay] applied to $R"
