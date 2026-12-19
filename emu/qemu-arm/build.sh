#!/bin/sh
# Builds the static-pie qemu-arm interpreter embedded in the x86-64 user-mode VM's initramfs:
# QEMU arm-linux-user from the pinned release matching our bundled QEMU, with every patch in
# emu/qemu-arm/series applied in order.
#
#   build.sh [--headers <kernel headers dir>] <work dir> <output qemu-arm>
#
# When --headers is given (the directory populated by `make headers_install` from our 6.6 guest
# kernel tree), its `include/drm/` directory is exposed as `<libdrm/...>` (`drm.h`, `i915_drm.h`,
# `virtgpu_drm.h`, etc., header-only, no link dependency) so QEMU enables HAVE_DRM_H and upstream
# DRM_IOCTL_VERSION translation as well as our virtgpu/DRM ioctl patches.
#
# Needs gcc, python3, meson, ninja, pkg-config, git, curl, readelf, strip, and static development
# libraries for glibc, glib2, pcre2 and zlib (on Fedora: glibc-static, glib2-static, pcre2-static,
# zlib-ng-compat-static). The work dir must live on a fast case-sensitive filesystem: on Windows,
# WSL's own ext4 disk, never a mounted Windows drive (`/mnt/<letter>`).
#
# The release is fetched into <work dir> and verified against the SHA-256 checksum below. The
# patched source tree is <work dir>/qemu; it is rebuilt cleanly whenever the script, series, any
# patch, kernel headers, or compiler changes.
set -eu
export LC_ALL=C

HEADERS_DIR=
while [ $# -gt 0 ]; do
    case "$1" in
        --headers)
            [ $# -ge 2 ] || { echo "build.sh: --headers requires a value" >&2; exit 2; }
            HEADERS_DIR=$(realpath -m "$2")
            shift 2
            ;;
        --)
            shift
            break
            ;;
        -*)
            echo "build.sh: unknown option $1" >&2
            exit 2
            ;;
        *)
            break
            ;;
    esac
done

[ $# -eq 2 ] || {
    echo "usage: build.sh [--headers <kernel headers dir>] <work dir> <output qemu-arm>" >&2
    exit 2
}
WORK=$(mkdir -p "$1" && realpath "$1")
OUT=$(realpath -m "$2")
HERE=$(cd "$(dirname "$0")" && pwd)
case "$WORK" in /|"${HOME:-/}"|"$HERE"|"$HERE"/*) echo "build.sh: unsafe work dir $WORK" >&2; exit 2 ;; esac
case "$HERE" in "$WORK"|"$WORK"/*) echo "build.sh: unsafe work dir $WORK" >&2; exit 2 ;; esac
case "$OUT" in "$WORK"/*) echo "build.sh: output $OUT inside the work dir" >&2; exit 2 ;; esac
[ -d "$OUT" ] && { echo "build.sh: output $OUT is a directory" >&2; exit 2; }

QEMU=qemu-11.2.0
QEMU_URL=https://download.qemu.org/$QEMU.tar.xz
QEMU_SHA256=baae6eac4a6dbeffaff194e23f0fe7f72514480071bb2d0f0e9b70c3b4aaded5

SERIES=$HERE/series
TREE=$WORK/qemu
BUILD=$WORK/build

# The patches of the series, one file name per line, relative to this directory; blank lines and
# lines starting with # are skipped.
patches() {
    sed -e 's/[[:space:]]*$//' -e '/^#/d' -e '/^$/d' "$SERIES"
}
patches | while read -r patch; do
    [ -f "$HERE/$patch" ] || { echo "build.sh: series names a missing patch: $patch" >&2; exit 2; }
done

# Fail fast with a clear message if the host lacks static libraries needed by `configure --static`.
check_static_deps() {
    if ! printf 'int main(void){return 0;}\n' | gcc -x c -fPIE -static-pie - -o "$WORK/static-probe" 2>/dev/null; then
        rm -f "$WORK/static-probe"
        echo "build.sh: static-pie linking failed (missing glibc-static?)" >&2
        exit 1
    fi
    rm -f "$WORK/static-probe"
    glib_flags=$(pkg-config --static --cflags --libs glib-2.0 2>/dev/null || true)
    if [ -z "$glib_flags" ] || \
        ! printf '#include <glib.h>\nint main(void){return (int)g_get_monotonic_time() & 0;}\n' | \
        gcc -x c -fPIE -static-pie - $glib_flags -o "$WORK/glib-probe" 2>/dev/null; then
        rm -f "$WORK/glib-probe"
        echo "build.sh: static glib-2.0 linking failed (missing glib2-static / pcre2-static / zlib-ng-compat-static?)" >&2
        exit 1
    fi
    rm -f "$WORK/glib-probe"
}

# Compute the configuration stamp without masking command errors behind a pipeline.
configuration() {
    stamp_in=$WORK/configuration.in
    {
        cat "$0" "$SERIES"
        patches | while read -r patch; do cat "$HERE/$patch"; done
        printf 'headers=%s\n' "${HEADERS_DIR:+1}"
        if [ -n "$HEADERS_DIR" ]; then
            find "$HEADERS_DIR/include/drm" -maxdepth 1 -type f -name '*.h' | sort | \
                xargs sha256sum
        fi
        gcc --version
    } >"$stamp_in"
    sha256sum <"$stamp_in"
    rm -f "$stamp_in"
}

touch "$WORK/case-probe"
[ -e "$WORK/CASE-PROBE" ] && case_insensitive=1 || case_insensitive=
rm -f "$WORK/case-probe"
[ -z "$case_insensitive" ] || { echo "build.sh: $WORK is case-insensitive" >&2; exit 2; }

check_static_deps

# Stage <libdrm/...> from our kernel's uapi headers so QEMU's configure sets HAVE_DRM_H without
# requiring host libdrm-devel.
EXTRA_CFLAGS=
if [ -n "$HEADERS_DIR" ]; then
    for hdr in drm.h i915_drm.h virtgpu_drm.h; do
        [ -f "$HEADERS_DIR/include/drm/$hdr" ] || {
            echo "build.sh: $HEADERS_DIR/include/drm/$hdr not found (run make kernel-x86 first)" >&2
            exit 2
        }
    done
    case "$WORK" in
        *[[:space:]]*)
            echo "build.sh: work dir $WORK must not contain whitespace when --headers is used" >&2
            exit 2
            ;;
    esac
    UAPI_INC=$WORK/uapi-include
    rm -rf "$UAPI_INC"
    mkdir -p "$UAPI_INC"
    ln -s "$HEADERS_DIR/include/drm" "$UAPI_INC/libdrm"
    EXTRA_CFLAGS="-I$UAPI_INC"
fi

fetch() {
    if [ -f "$3" ] && echo "$2  $3" | sha256sum -c --status -; then
        return
    fi
    curl -sSfL "$1" -o "$3.part"
    echo "$2  $3.part" | sha256sum -c --quiet -
    mv "$3.part" "$3"
}

tarball=$WORK/$QEMU.tar.xz
fetch "$QEMU_URL" "$QEMU_SHA256" "$tarball"

config=$(configuration)
if [ "$config" != "$(cat "$WORK/configuration" 2>/dev/null)" ]; then
    rm -rf "$TREE" "$BUILD" "$WORK/configuration" "$WORK/unpacking"
    mkdir "$WORK/unpacking"
    tar xf "$tarball" -C "$WORK/unpacking"
    new=$WORK/unpacking/$QEMU
    patches | while read -r patch; do
        echo "build.sh: applying $patch"
        (cd "$new" && GIT_CEILING_DIRECTORIES="$WORK/unpacking" git apply "$HERE/$patch")
    done
    mv "$new" "$TREE"
    rmdir "$WORK/unpacking"
    mkdir -p "$BUILD"
    (
        cd "$BUILD"
        set -- \
            --static \
            --enable-pie \
            --target-list=arm-linux-user \
            --disable-system \
            --disable-tools \
            --disable-docs \
            --disable-guest-agent \
            --disable-capstone \
            --disable-plugins \
            --disable-selinux \
            --disable-werror
        if [ -n "$EXTRA_CFLAGS" ]; then
            set -- "$@" "--extra-cflags=$EXTRA_CFLAGS"
        fi
        "$TREE/configure" "$@"
    )
    if [ -n "$HEADERS_DIR" ] && ! grep -qE '^#define HAVE_DRM_H([[:space:]]|$)' "$BUILD/config-host.h"; then
        echo "build.sh: HAVE_DRM_H was not enabled despite --headers $HEADERS_DIR" >&2
        exit 1
    fi
    echo "$config" >"$WORK/configuration"
fi

ninja -C "$BUILD" -j"$(nproc)" qemu-arm

# Verify the output is a true static-pie (ET_DYN) executable with no PT_INTERP and zero NEEDED
# shared libraries: non-PIE static binaries load at 0x400000 and collide with guest_base=0.
bin=$BUILD/qemu-arm
elf_type=$(readelf -h "$bin" | awk '/Type:/{print $2}')
if [ "$elf_type" != "DYN" ]; then
    echo "build.sh: expected PIE (DYN) qemu-arm for guest_base=0, got $elf_type" >&2
    exit 1
fi
if readelf -l "$bin" 2>/dev/null | grep -q '[[:space:]]INTERP[[:space:]]'; then
    echo "build.sh: qemu-arm has a dynamic interpreter (PT_INTERP)" >&2
    exit 1
fi
if readelf -d "$bin" 2>/dev/null | grep -q '(NEEDED)'; then
    echo "build.sh: qemu-arm has dynamic shared library dependencies" >&2
    exit 1
fi

mkdir -p "$(dirname "$OUT")"
strip --strip-unneeded -o "$OUT.part" "$bin"
chmod 0755 "$OUT.part"
mv "$OUT.part" "$OUT"
echo "build.sh: $OUT ($QEMU, static-pie)"
