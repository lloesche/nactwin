#!/bin/sh
# Builds the emulator's guest kernel: Linux for ARM (QEMU "virt", nac-virt.config) or x86-64
# (QEMU "q35", nac-x86.config), configured with exactly what the architecture's config lists (on
# top of allnoconfig), and every patch the series file lists, applied in its order; and the
# guest's module files: the kernel's own modules with their index, and the module sets in
# modules/.
#
#   build.sh [--arch arm|x86_64] [--headers <output headers dir>] \
#     <work dir> <output image> <output module tree>
#
# The module tree holds guest files by their path (lib/modules/...), installed into the guest
# with the kernel:
# - the kernel's own modules (the options set to m, which the firmware loads by name, such as
#   the loopback sound card) and its module index (depmod's files), so the firmware's modprobe
#   finds them and the modules built into the kernel (the Bluetooth service loads tun);
# - each external module set in modules/<set>, built with Kbuild or, for a set with a source
#   file (URL and SHA-256), the upstream release's Makefile against KERNEL_DIR. The install file
#   gives the guest paths for drivers loaded by path or by name. NAME=value lines define $NAME
#   for subsequent paths ($release is the guest kernel's release).
#
# Needs an ARM cross compiler ($CROSS_COMPILE, default arm-linux-gnu-), make, flex, bison, bc,
# perl, git (to apply the patches), curl and depmod. The work dir must be on a case-sensitive
# filesystem (the kernel's sources have names that differ only in case): on Windows, WSL's own
# disk, not a Windows drive.
#
# The release is fetched into <work dir> and checked against the checksum below (from
# kernel.org's signed sha256sums, the tarball itself signed by its maintainer). The patched,
# configured tree is <work dir>/linux; it is built incrementally, and made anew from the tarball
# whenever the configuration changes: the series, a patch, the options, this script or the
# compiler.
set -eu
export LC_ALL=C

TARGET_ARCH=arm
HEADERS_OUT=
while [ $# -gt 0 ]; do
    case "$1" in
        --arch)
            [ $# -ge 2 ] || { echo "build.sh: --arch requires a value" >&2; exit 2; }
            TARGET_ARCH=$2
            shift 2
            ;;
        --headers)
            [ $# -ge 2 ] || { echo "build.sh: --headers requires a value" >&2; exit 2; }
            HEADERS_OUT=$(realpath -m "$2")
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

[ $# -eq 3 ] || {
    echo "usage: build.sh [--arch arm|x86_64] [--headers <dir>] <work dir> <output image> <output module tree>" >&2
    exit 2
}
WORK=$(mkdir -p "$1" && realpath "$1")
OUT=$(realpath -m "$2")
MODULES_OUT=$(realpath -m "$3")
HERE=$(cd "$(dirname "$0")" && pwd)
case "$WORK" in /|"${HOME:-/}"|"$HERE"|"$HERE"/*) echo "build.sh: unsafe work dir $WORK" >&2; exit 2 ;; esac
case "$HERE" in "$WORK"|"$WORK"/*) echo "build.sh: unsafe work dir $WORK" >&2; exit 2 ;; esac
case "$OUT" in "$WORK"/*) echo "build.sh: output $OUT inside the work dir" >&2; exit 2 ;; esac
[ -d "$OUT" ] && { echo "build.sh: output $OUT is a directory" >&2; exit 2; }
check_output_dir() {
    dir=$1
    label=$2
    case "$dir" in "$WORK"|"$WORK"/*|/|"${HOME:-/}"|"$HERE"|"$HERE"/*)
        echo "build.sh: unsafe $label $dir" >&2; exit 2 ;; esac
    case "$WORK" in "$dir"|"$dir"/*)
        echo "build.sh: $label $dir is a parent of work dir $WORK" >&2; exit 2 ;; esac
    case "$HERE" in "$dir"|"$dir"/*)
        echo "build.sh: $label $dir is a parent of $HERE" >&2; exit 2 ;; esac
    if [ "$dir" = "$OUT" ]; then
        echo "build.sh: $label $dir collides with output image $OUT" >&2; exit 2
    fi
}
check_output_dir "$MODULES_OUT" "module tree"
if [ -n "$HEADERS_OUT" ]; then
    check_output_dir "$HEADERS_OUT" "headers dir"
    if [ "$HEADERS_OUT" = "$MODULES_OUT" ]; then
        echo "build.sh: headers dir $HEADERS_OUT collides with module tree" >&2; exit 2
    fi
fi

LINUX=linux-6.6.165
LINUX_URL=https://cdn.kernel.org/pub/linux/kernel/v6.x/$LINUX.tar.xz
LINUX_SHA256=d843e7bf83dda952fd3630f3eca90130898c96727af8801eaf12b5b27d6b4d08

case "$TARGET_ARCH" in
    arm)
        export ARCH=arm
        export CROSS_COMPILE=${CROSS_COMPILE:-arm-linux-gnu-}
        OPTIONS=$HERE/nac-virt.config
        IMAGE_TARGET=zImage
        IMAGE_PATH=arch/arm/boot/zImage
        ;;
    x86_64)
        export ARCH=x86_64
        export CROSS_COMPILE=${CROSS_COMPILE:-}
        OPTIONS=$HERE/nac-x86.config
        IMAGE_TARGET=bzImage
        IMAGE_PATH=arch/x86/boot/bzImage
        ;;
    *)
        echo "build.sh: unsupported architecture $TARGET_ARCH (expected arm or x86_64)" >&2
        exit 2
        ;;
esac
# The same sources and configuration give the same image, wherever and whenever it is built
# (the build time is the release's, below).
export KBUILD_BUILD_USER=nactwin KBUILD_BUILD_HOST=nactwin KBUILD_BUILD_VERSION=1
SERIES=$HERE/series
TREE=$WORK/linux

# The patches of the series, one file name per line, relative to this directory; blank lines
# and lines starting with # are skipped.
patches() {
    sed -e 's/[[:space:]]*$//' -e '/^#/d' -e '/^$/d' "$SERIES"
}
patches | while read -r patch; do
    [ -f "$HERE/$patch" ] || { echo "build.sh: series names a missing patch: $patch" >&2; exit 2; }
done

# Everything the tree depends on besides the release: when any of it changes, the tree is made
# anew and built from scratch. Write inputs to a file before hashing so errors aren't masked by
# the pipe.
configuration() {
    "${CROSS_COMPILE}gcc" --version >/dev/null
    stamp_in=$WORK/configuration.in
    {
        printf 'arch=%s\n' "$TARGET_ARCH"
        cat "$0" "$SERIES" "$OPTIONS"
        patches | while read -r patch; do cat "$HERE/$patch"; done
        "${CROSS_COMPILE}gcc" --version
    } >"$stamp_in"
    sha256sum <"$stamp_in"
    rm -f "$stamp_in"
}

# Kernel trees need a case-sensitive filesystem; a case-insensitive one silently merges files.
touch "$WORK/case-probe"
[ -e "$WORK/CASE-PROBE" ] && case_insensitive=1 || case_insensitive=
rm -f "$WORK/case-probe"
[ -z "$case_insensitive" ] || { echo "build.sh: $WORK is case-insensitive" >&2; exit 2; }

# Keep each release in the work directory only after verifying its checksum.
fetch() {
    if [ -f "$3" ] && echo "$2  $3" | sha256sum -c --status -; then
        return
    fi
    curl -sSfL "$1" -o "$3.part"
    echo "$2  $3.part" | sha256sum -c --quiet -
    mv "$3.part" "$3"
}

tarball=$WORK/$LINUX.tar.xz
fetch "$LINUX_URL" "$LINUX_SHA256" "$tarball"

# The tree: unpacked, patched and configured aside, and moved into place only when all that
# succeeded, so an interrupted run never leaves a half-made tree that looks complete. The stamp
# says how the tree was made (not whether a build succeeded): an interrupted build resumes.
config=$(configuration)
if [ "$config" != "$(cat "$WORK/configuration" 2>/dev/null)" ]; then
    rm -rf "$TREE" "$WORK/configuration" "$WORK/unpacking"
    mkdir "$WORK/unpacking"
    tar xf "$tarball" -C "$WORK/unpacking"
    new=$WORK/unpacking/$LINUX
    # git apply: all or nothing per patch, and no fuzz. The ceiling keeps it from taking a
    # repository around the work dir for the tree's own.
    patches | while read -r patch; do
        echo "build.sh: applying $patch"
        (cd "$new" && GIT_CEILING_DIRECTORIES="$WORK/unpacking" git apply "$HERE/$patch")
    done
    make -C "$new" -s allnoconfig KCONFIG_ALLCONFIG="$OPTIONS"
    # Every line of the configuration has to survive: an option whose dependencies aren't met is
    # dropped by Kconfig without an error.
    missing=$(grep -E '^(CONFIG_|# CONFIG_.* is not set$)' "$OPTIONS" |
        grep -vxF -f "$new/.config" || true)
    if [ -n "$missing" ]; then
        printf 'build.sh: not in the configuration (dependencies unmet?):\n%s\n' "$missing" >&2
        exit 1
    fi
    mv "$new" "$TREE"
    rmdir "$WORK/unpacking"
    echo "$config" >"$WORK/configuration"
fi

KBUILD_BUILD_TIMESTAMP=$(date -u -r "$TREE/Makefile")
export KBUILD_BUILD_TIMESTAMP
make -C "$TREE" -s -j"$(nproc)" "$IMAGE_TARGET" modules
mkdir -p "$(dirname "$OUT")"
cp "$TREE/$IMAGE_PATH" "$OUT.part"
mv "$OUT.part" "$OUT"
echo "build.sh: $OUT ($LINUX, $TARGET_ARCH)"

if [ -n "$HEADERS_OUT" ]; then
    hdr_parent=$(dirname "$HEADERS_OUT")
    mkdir -p "$hdr_parent"
    hdr_new="$HEADERS_OUT.new.$$"
    hdr_old="$HEADERS_OUT.old.$$"
    rm -rf "$hdr_new" "$hdr_old"
    make -C "$TREE" -s headers_install INSTALL_HDR_PATH="$hdr_new"
    if [ -e "$HEADERS_OUT" ]; then
        mv "$HEADERS_OUT" "$hdr_old"
    fi
    mv "$hdr_new" "$HEADERS_OUT"
    rm -rf "$hdr_old"
    echo "build.sh: $HEADERS_OUT"
fi

# The module tree, made aside and moved into place whole.
release=$(cat "$TREE/include/config/kernel.release")
tree=$WORK/module-tree
rm -rf "$tree" "$WORK/module-sets"
# Install the stripped modules and modules.builtin without indexing the incomplete tree.
# The build link has no meaning in the guest.
make -C "$TREE" -s modules_install DEPMOD=true INSTALL_MOD_PATH="$tree" INSTALL_MOD_STRIP=1
rm -f "$tree/lib/modules/$release/build"
for set in "$HERE"/modules/*/; do
    [ -d "$set" ] || continue
    # External module sets default to ARM until ported to other architectures (an `arches` file
    # lists additional architectures, one per line).
    if [ "$TARGET_ARCH" != arm ]; then
        if [ ! -f "$set/arches" ] || ! grep -qx "$TARGET_ARCH" "$set/arches"; then
            continue
        fi
    fi
    name=$(basename "$set")
    build=$WORK/module-sets/$name
    mkdir -p "$build"
    if [ -f "$set/source" ]; then
        read -r url digest < "$set/source"
        archive=$WORK/$name-$digest.tar.gz
        fetch "$url" "$digest" "$archive"
        tar xf "$archive" -C "$build" --strip-components=1
        if [ -f "$set/source.patch" ]; then
            GIT_CEILING_DIRECTORIES="$WORK" git -C "$build" apply "$set/source.patch"
        fi
        make -C "$build" -s KERNEL_DIR="$TREE"
    else
        cp "$set"/* "$build/"
        make -C "$TREE" -s M="$build" modules
    fi
    # Lines are a module and its path, or a NAME=value the paths after it use as $NAME.
    sed -e 's/[[:space:]]*$//' -e '/^#/d' -e '/^$/d' "$set/install" | while read -r module path; do
        case $module in *=*) eval "$module"; continue ;; esac
        path=$(eval "printf %s \"$path\"")
        mkdir -p "$tree$(dirname "$path")"
        "${CROSS_COMPILE}strip" --strip-debug -o "$tree$path" "$build/$module"
    done
    echo "build.sh: modules of $name"
done
# External modules installed for this release must also be visible to modprobe.
depmod -ae -F "$TREE/System.map" -b "$tree" "$release"
rm -rf "$MODULES_OUT"
mkdir -p "$(dirname "$MODULES_OUT")"
mv "$tree" "$MODULES_OUT"
echo "build.sh: $MODULES_OUT"
