#!/bin/sh
# Builds QEMU for macOS on Apple silicon: qemu-system-aarch64 with everything the emulated machine
# uses, from the pinned releases in the vendor folder. There is no ready-made build to use instead:
# QEMU publishes only sources, and Homebrew's build has no usb-redir and works only where Homebrew
# is installed.
#
#   build.sh <vendor dir> <work dir> <output dir>
#
# The output is a folder that works in any place:
#   qemu-system-aarch64   signed ad hoc with the entitlement macOS wants for using its hypervisor
#   share/                what QEMU loads at run time
#   COPYING*, licenses/   the licences of QEMU and of the libraries linked into it
# The libraries are linked statically, so the program needs nothing but macOS itself.
#
# Needs macOS 15 or later and Apple's command line tools (xcode-select --install). The build tools
# they lack (a recent Python, meson, ninja, pkgconf) come out of the vendor folder too, so neither
# Homebrew nor an administrator is needed, and nothing is written outside the two folders. JOBS
# limits the parallel jobs.
#
# nac-fetch fills the vendor folder (`make qemu-macos` runs it). An output whose inputs haven't
# changed (this script, the releases, the compiler and its SDK) is left alone; otherwise everything
# is built anew. The work dir is emptied after a successful build; after a failed one it has every
# step's log in <work dir>/log.
set -eu
export LC_ALL=C

fail() {
    echo "build.sh: $*" >&2
    exit 1
}

[ "$#" -eq 3 ] || { echo "usage: build.sh <vendor dir> <work dir> <output dir>" >&2; exit 2; }
[ "$(uname -sm)" = "Darwin arm64" ] || fail "this builds on Apple silicon Macs only"
xcrun --find clang >/dev/null 2>&1 ||
    fail "Apple's command line tools are missing: run xcode-select --install"

HERE=$(cd "$(dirname "$0")" && pwd)
VENDOR=$(cd "$1" && pwd)
WORK=$(mkdir -p "$2" && cd "$2" && pwd)
OUT=$(mkdir -p "$(dirname "$3")" && cd "$(dirname "$3")" && pwd)/$(basename "$3")
case "$VENDOR$WORK$OUT" in
    *[[:space:]]*) fail "the paths must not contain spaces: $VENDOR, $WORK, $OUT" ;;
esac
case "$OUT/" in "$WORK"/*) fail "output $OUT inside the work dir" ;; esac
case "$WORK/" in "$OUT"/*) fail "work dir $WORK inside the output" ;; esac
# In the output: what it was built from. It also tells a folder of ours from anyone else's.
STAMP=.built
[ ! -e "$OUT" ] || [ -f "$OUT/$STAMP" ] || fail "$OUT exists and isn't from this script"

# Neither the user's shell nor the make that runs this may change the build: only macOS' own tools
# are found, and what compilers, make, Python and pkg-config read from the environment is cleared.
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
unset CC CXX OBJC CPP AR RANLIB LD CFLAGS CPPFLAGS CXXFLAGS OBJCFLAGS LDFLAGS SDKROOT \
    CPATH C_INCLUDE_PATH LIBRARY_PATH DYLD_LIBRARY_PATH DYLD_FALLBACK_LIBRARY_PATH \
    PKG_CONFIG PKG_CONFIG_PATH PYTHONPATH PYTHONHOME VIRTUAL_ENV NINJA DESTDIR \
    MAKEFLAGS MFLAGS MAKELEVEL
# The first release whose hypervisor has the machine's interrupt controller.
export MACOSX_DEPLOYMENT_TARGET=15.0

SOURCES="dtc.tar.xz glib.tar.xz libffi.tar.gz libpng.tar.xz libslirp.tar.gz libusb.tar.bz2
    pcre2.tar.bz2 pixman.tar.gz pkgconf.tar.xz proxy-libintl.tar.gz qemu.tar.xz usbredir.tar.xz"
WHEELS="python-packaging.whl python-setuptools.whl python-wheel.whl"
PYTHON=python-macos.tar.gz
NINJA=ninja-macos.zip

# shellcheck disable=SC2086 # the lists are file names without spaces
inputs=$(cd "$VENDOR" && shasum -a 256 $SOURCES $WHEELS $PYTHON $NINJA "$HERE/build.sh") ||
    fail "$VENDOR isn't complete"
inputs="$inputs
$(xcrun clang --version)
SDK $(xcrun --show-sdk-version)"
if [ "$inputs" = "$(cat "$OUT/$STAMP" 2>/dev/null)" ]; then
    echo "build.sh: $OUT is up to date"
    exit 0
fi

JOBS=${JOBS:-$(sysctl -n hw.ncpu)}
SRC=$WORK/src
BUILD=$WORK/build
PREFIX=$WORK/prefix
LOG=$WORK/log
# Only what this script makes in the work dir.
clean() {
    for folder in src build prefix log python tmp; do
        rm -rf "${WORK:?}/${folder:?}"
    done
}
clean
mkdir -p "$SRC" "$BUILD" "$PREFIX/bin" "$LOG" "$WORK/tmp"
export TMPDIR="$WORK/tmp"

# Runs a step with its output in a log, and shows the log's end if it fails. (A step's commands
# are joined with && because the shell doesn't stop at a failing one here.)
step() { # name command...
    name=$1
    shift
    echo "build.sh: $name"
    "$@" >"$LOG/$name.log" 2>&1 || {
        tail -n 40 "$LOG/$name.log" >&2
        fail "$name failed; the whole log is $LOG/$name.log"
    }
}

unpack() { # archive folder
    mkdir -p "$2"
    tar xf "$VENDOR/$1" -C "$2" --strip-components=1
}
for source in $SOURCES; do
    unpack "$source" "$SRC/${source%.tar.*}"
done

# The build tools. Python runs from any folder, and wheels are archives of what goes into its
# package folder; meson's is in QEMU's release.
unpack "$PYTHON" "$WORK/python"
PY=$WORK/python/bin/python3
PACKAGES=$("$PY" -c 'import site; print(site.getsitepackages()[0])')
for wheel in $WHEELS; do
    "$PY" -m zipfile -e "$VENDOR/$wheel" "$PACKAGES"
done
"$PY" -m zipfile -e "$SRC"/qemu/python/wheels/meson-*.whl "$PACKAGES"
"$PY" -m zipfile -e "$VENDOR/$NINJA" "$PREFIX/bin"
chmod +x "$PREFIX/bin/ninja"
export PATH="$PREFIX/bin:$PATH"

# Only what is built here is found, never the Mac's Homebrew. pkgconf takes the prefix it is
# installed in for the system's and would leave its folders out of the compiler's options.
export PKG_CONFIG="$PREFIX/bin/pkgconf" PKG_CONFIG_LIBDIR="$PREFIX/lib/pkgconfig"
export PKG_CONFIG_SYSTEM_INCLUDE_PATH=/usr/include PKG_CONFIG_SYSTEM_LIBRARY_PATH=/usr/lib
# macOS has zlib, but no description of it for pkg-config, which libpng's asks for.
mkdir -p "$PREFIX/lib/pkgconfig"
cat >"$PREFIX/lib/pkgconfig/zlib.pc" <<EOF
Name: zlib
Description: macOS' own zlib
Version: $(sed -n 's/^#define ZLIB_VERSION "\(.*\)"$/\1/p' "$(xcrun --show-sdk-path)/usr/include/zlib.h")
Libs: -lz
EOF

autotools() ( # name [configure option...]
    cd "$SRC/$1" && shift &&
        ./configure --prefix="$PREFIX" --disable-shared --enable-static "$@" &&
        make -j"$JOBS" && make install
)
meson() ( # name [meson option...]
    name=$1 && shift &&
        "$PY" -m mesonbuild.mesonmain setup "$BUILD/$name" "$SRC/$name" --prefix="$PREFIX" \
            --libdir=lib --buildtype=release --default-library=static --wrap-mode=nodownload "$@" &&
        ninja -C "$BUILD/$name" -j"$JOBS" install
)

# glib takes this small replacement of gettext's libintl from its subprojects folder, under the
# name it gives there.
INTL=$SRC/glib/subprojects/$(
    sed -n 's/^directory *= *//p' "$SRC/glib/subprojects/proxy-libintl.wrap")
mv "$SRC/proxy-libintl" "$INTL"
# QEMU's release has only a reference to this one's repository.
mv "$SRC/dtc" "$SRC/qemu/subprojects/dtc"

for library in pkgconf libffi pcre2 libpng; do
    step "$library" autotools "$library"
done
step glib meson glib -Dtests=false -Dintrospection=disabled
step pixman meson pixman -Dtests=disabled -Ddemos=disabled
step libslirp meson libslirp
# QEMU uses only usbredir's protocol parser, which isn't built without the part that needs libusb.
step libusb autotools libusb
step usbredir meson usbredir -Dtools=disabled -Dtests=disabled

# The libraries are static, so QEMU has to link what they need as well.
printf '#!/bin/sh\nexec "%s" --static "$@"\n' "$PREFIX/bin/pkgconf" >"$PREFIX/bin/pkgconf-static"
chmod +x "$PREFIX/bin/pkgconf-static"
qemu() (
    mkdir "$BUILD/qemu" && cd "$BUILD/qemu" &&
        # QEMU finds its data relative to the program: share/ beside it. Nothing is installed in
        # the prefix itself.
        PKG_CONFIG="$PREFIX/bin/pkgconf-static" "$SRC/qemu/configure" --python="$PY" \
            --prefix=/qemu --bindir=/qemu --datadir=/qemu --with-suffix=share \
            --target-list=aarch64-softmmu --without-default-features --disable-download \
            --disable-docs --disable-debug-info --disable-werror --enable-fdt=internal \
            --enable-hvf --enable-tcg --enable-coreaudio --enable-pixman --enable-png \
            --enable-slirp --enable-usb-redir --enable-virtfs --enable-vnc &&
        ninja -j"$JOBS" qemu-system-aarch64
)
step qemu qemu

# The folder is put together beside the output, checked there, and then takes its place.
NEW=$OUT.new
rm -rf "${NEW:?}"
mkdir -p "$NEW/share" "$NEW/licenses"
PROGRAM=$NEW/qemu-system-aarch64
# Its content alone, which has the signature in it. The icon QEMU's build attaches as a resource
# fork would be lost in archives anyway.
cat "$BUILD/qemu/qemu-system-aarch64" >"$PROGRAM"
chmod 755 "$PROGRAM"
cp -R "$SRC/qemu/pc-bios/keymaps" "$SRC/qemu/pc-bios/efi-virtio.rom" "$NEW/share/"
cp "$SRC/qemu/COPYING" "$SRC/qemu/COPYING.LIB" "$NEW/"
licence() { # library file
    mkdir -p "$NEW/licenses/$1"
    cp "$2" "$NEW/licenses/$1/"
}
licence dtc "$SRC/qemu/subprojects/dtc/README.license"
licence glib "$SRC/glib/COPYING"
licence libffi "$SRC/libffi/LICENSE"
licence libpng "$SRC/libpng/LICENSE"
licence libslirp "$SRC/libslirp/COPYRIGHT"
licence pcre2 "$SRC/pcre2/LICENCE.md"
licence pixman "$SRC/pixman/COPYING"
licence proxy-libintl "$INTL/COPYING"
licence usbredir "$SRC/usbredir/COPYING.LIB"

foreign=$(otool -L "$PROGRAM" | sed -e 1d -e 's/ (.*//' -e 's/^[[:space:]]*//' |
    grep -v -e '^/usr/lib/' -e '^/System/Library/' || true)
[ -z "$foreign" ] || fail "QEMU needs libraries macOS doesn't have: $foreign"
codesign --verify "$PROGRAM" || fail "QEMU's signature is broken"
codesign -d --entitlements - --xml "$PROGRAM" 2>/dev/null |
    grep -q com.apple.security.hypervisor || fail "QEMU lacks the hypervisor entitlement"
offers() { # option name...
    option=$1
    shift
    offered=$("$PROGRAM" -M none "$option" help 2>&1) || fail "QEMU doesn't run: $offered"
    for wanted; do
        printf '%s\n' "$offered" | grep -q -w -e "$wanted" || fail "QEMU has no $option $wanted"
    done
}
offers -accel hvf
offers -audiodev coreaudio
offers -netdev hubport stream user
offers -device emmc qemu-xhci sdhci-pci usb-redir virtconsole virtio-9p-pci virtio-blk-pci \
    virtio-gpu-pci virtio-net-pci virtio-rng-pci virtio-serial-pci virtio-sound-pci virtserialport

printf '%s\n' "$inputs" >"$NEW/$STAMP"
rm -rf "${OUT:?}"
mv "$NEW" "$OUT"
clean
echo "build.sh: $OUT ($("$OUT/qemu-system-aarch64" --version | head -n 1))"
