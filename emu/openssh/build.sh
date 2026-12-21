#!/bin/sh
# Builds static musl OpenSSH binaries (sshd, sshd-session, sftp-server and ssh-keygen) for the
# emulator's user-mode VM from the pinned upstream OpenSSH Portable release.
#
#   build.sh <vendor dir> <work dir> <out dir>
#
# The release is <vendor dir>/openssh.tar.gz, fetched and checked by nac-fetch (`make openssh`
# runs it).
#
# Produces a guest payload tree and license under <out dir>:
#   <out dir>/payload/usr/bin/{sshd,sftp-server,ssh-keygen}
#   <out dir>/payload/usr/lib/nac-emu/ssh/sshd-session
#   <out dir>/LICENCE
#
# Needs musl-gcc + musl-libc-static (Fedora: `dnf install musl-gcc musl-libc-static`), make, tar,
# readelf and strip. Run with <work dir> on a fast case-sensitive filesystem (WSL ext4 on
# Windows). Built against musl so /etc/passwd resolves in-process without glibc NSS dlopen, and
# with --without-openssl --without-zlib so OpenSSH uses its built-in Ed25519/Curve25519/ChaCha20
# and AES cryptography with zero external libraries.
#
# $GUEST_ARCH is the architecture, x86_64 or aarch64, and has to be the one musl-gcc compiles for;
# by default, this machine's.
set -eu
export LC_ALL=C
. "$(dirname "$0")/../guest-arch.sh"
require_compiler musl-gcc

[ "$#" -eq 3 ] || { echo "usage: build.sh <vendor dir> <work dir> <out dir>" >&2; exit 2; }
VENDOR=$(realpath "$1")
shift
WORK=$(mkdir -p "$1" && realpath "$1")
OUT=$(mkdir -p "$2" && realpath "$2")

for tool in musl-gcc make tar readelf strip; do
    command -v "$tool" >/dev/null 2>&1 || {
        echo "build.sh: missing required tool: $tool" >&2
        exit 1
    }
done

JOBS=${JOBS:-$(nproc)}

TREE=$WORK/openssh
BUILD=$WORK/build
rm -rf "$TREE" "$BUILD"
mkdir -p "$TREE" "$BUILD"
tar xf "$VENDOR/openssh.tar.gz" -C "$TREE" --strip-components=1

# --with-sandbox=no: musl-devel ships no Linux seccomp headers and OpenSSH's rlimit select()
# configure probe fails under WSL/Linux; privsep still drops to user sshd chrooted in /var/empty.
(
    cd "$BUILD"
    "$TREE/configure" \
        CC=musl-gcc \
        CFLAGS="-O2" \
        LDFLAGS="-static" \
        --host="$GUEST_ARCH-linux-musl" \
        --prefix=/usr \
        --sysconfdir=/etc/ssh \
        --libexecdir=/usr/lib/nac-emu/ssh \
        --with-privsep-path=/var/empty \
        --with-privsep-user=sshd \
        --with-pid-dir=/run \
        --without-openssl \
        --without-zlib \
        --without-pam \
        --without-selinux \
        --with-sandbox=no \
        --disable-security-key \
        --disable-lastlog \
        --disable-utmp \
        --disable-utmpx \
        --disable-wtmp \
        --disable-wtmpx \
        --disable-strip
)

make -C "$BUILD" -j"$JOBS" sshd sshd-session sftp-server ssh-keygen

for bin in sshd sshd-session sftp-server ssh-keygen; do
    if readelf -l "$BUILD/$bin" | grep -q '[[:space:]]INTERP[[:space:]]' || \
       readelf -d "$BUILD/$bin" | grep -q '(NEEDED)'; then
        echo "build.sh: $bin is not statically linked" >&2
        exit 1
    fi
done

stage=$OUT/.staging.$$
trap 'rm -rf "$stage"' EXIT INT TERM
mkdir -p "$stage/payload/usr/bin" "$stage/payload/usr/lib/nac-emu/ssh"
for bin in sshd sftp-server ssh-keygen; do
    strip --strip-unneeded -o "$stage/payload/usr/bin/$bin" "$BUILD/$bin"
    chmod 0755 "$stage/payload/usr/bin/$bin"
done
strip --strip-unneeded -o "$stage/payload/usr/lib/nac-emu/ssh/sshd-session" "$BUILD/sshd-session"
chmod 0755 "$stage/payload/usr/lib/nac-emu/ssh/sshd-session"
cp "$TREE/LICENCE" "$stage/LICENCE"
chmod 0644 "$stage/LICENCE"

rm -rf "$OUT/payload" "$OUT/LICENCE"
mv "$stage/payload" "$OUT/payload"
mv "$stage/LICENCE" "$OUT/LICENCE"
rmdir "$stage"
trap - EXIT INT TERM
echo "build.sh: $OUT ($("$OUT/payload/usr/bin/sshd" -V 2>&1), static $GUEST_ARCH musl)"
