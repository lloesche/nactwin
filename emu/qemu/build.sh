#!/bin/sh
# Builds QEMU with everything the emulated machine uses and nothing else, from the pinned releases
# in the vendor folder.
#
#   build.sh <macos|linux|windows> <vendor dir> <work dir> <output dir>
#
# The output is a folder that works in any place:
#   qemu-system-<arch>[.exe]   the program
#   share/                     what QEMU loads at run time
#   COPYING*, licenses/        the licences of QEMU and of the libraries it is built with
# and the few libraries that aren't linked into the program. Which those are, and what the system
# has to have, is told in the file for each system:
#   target-macos.sh            for Apple silicon, built on such a Mac with Apple's compiler
#   target-linux.sh            for x86-64, built on x86-64 Linux with Zig
#   target-windows.sh          for x86-64, built on x86-64 Linux with Zig as well
# That file also says what the build machine needs. The build tools many systems lack (a recent
# Python, meson, ninja, pkgconf) come out of the vendor folder, nothing has to be installed as
# administrator, and nothing is written outside the two folders. JOBS limits the parallel jobs.
#
# nac-fetch fills the vendor folder (`make qemu` runs it). An output whose inputs haven't changed
# (these scripts, the releases, the compiler) is left alone; otherwise everything is built anew.
# The work dir is emptied after a successful build; after a failed one it has every step's log in
# <work dir>/log.
set -eu
export LC_ALL=C

fail() {
    echo "build.sh: $*" >&2
    exit 1
}

[ "$#" -eq 4 ] || {
    echo "usage: build.sh <macos|linux|windows> <vendor dir> <work dir> <output dir>" >&2
    exit 2
}
TARGET=$1
HERE=$(cd "$(dirname "$0")" && pwd)
[ -f "$HERE/target-$TARGET.sh" ] || fail "no such system: $TARGET"
VENDOR=$(cd "$2" && pwd)
WORK=$(mkdir -p "$3" && cd "$3" && pwd)
OUT=$(mkdir -p "$(dirname "$4")" && cd "$(dirname "$4")" && pwd)/$(basename "$4")
case "$VENDOR$WORK$OUT" in
    *[[:space:]]*) fail "the paths must not contain spaces: $VENDOR, $WORK, $OUT" ;;
esac
case "$OUT/" in "$WORK"/*) fail "output $OUT inside the work dir" ;; esac
case "$WORK/" in "$OUT"/*) fail "work dir $WORK inside the output" ;; esac
# In the output: what it was built from. It also tells a folder of ours from anyone else's.
STAMP=.built
[ ! -e "$OUT" ] || [ -f "$OUT/$STAMP" ] || fail "$OUT exists and isn't from this script"

# Neither the user's shell nor the make that runs this may change the build: only the system's own
# tools are found, and what compilers, make, Python and pkg-config read from the environment is
# cleared.
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
unset CC CXX OBJC CPP AR NM RANLIB LD STRIP WINDRES \
    CFLAGS CPPFLAGS CXXFLAGS OBJCFLAGS LDFLAGS LIBS SDKROOT \
    CPATH C_INCLUDE_PATH LIBRARY_PATH LD_LIBRARY_PATH DYLD_LIBRARY_PATH \
    DYLD_FALLBACK_LIBRARY_PATH PKG_CONFIG PKG_CONFIG_PATH PYTHONPATH PYTHONHOME VIRTUAL_ENV \
    NINJA DESTDIR MAKEFLAGS MFLAGS MAKELEVEL

SRC=$WORK/src
BUILD=$WORK/build
PREFIX=$WORK/prefix
TOOLS=$WORK/tools
LOG=$WORK/log
# The output is put together beside its place and moved there once it is complete and checked.
NEW=$OUT.new

# What every system's QEMU is built from. The system's file adds its own.
SOURCES="dtc.tar.xz glib.tar.xz libpng.tar.xz libslirp.tar.gz libusb.tar.bz2
    pcre2.tar.bz2 pixman.tar.gz pkgconf.tar.xz proxy-libintl.tar.gz qemu.tar.xz usbredir.tar.xz"
WHEELS="python-packaging.whl python-setuptools.whl python-wheel.whl"
# More options for the libraries' configure scripts and for meson.
AUTOTOOLS_OPTIONS=
MESON_OPTIONS=
# Whether glib is linked into the program or a library beside it.
GLIB_LIBRARY=static

# The system's file sets
#   PYTHON, NINJA       the archives of these build tools
#   TOOL_ARCHIVES       other archives it uses, which it unpacks itself
#   BUILD_CC            the compiler for programs that run on the build machine
#   PROGRAM, ROMS       the program's file name, and which of QEMU's boot ROMs it needs
#   QEMU_OPTIONS        what its QEMU has besides what every system's has
#   JOBS                unless the caller has
# adds to the variables above, and defines
#   checksums file...   prints the files' SHA-256 checksums
#   compiler            prints what else the output depends on
#   prepare             puts the compiler and its settings in place
#   zlib                provides zlib: the system's, or one it builds
#   build_libraries     builds the libraries that only its QEMU uses
#   finish              puts its own files into $NEW and checks the program
. "$HERE/target-$TARGET.sh"

# shellcheck disable=SC2086 # the lists are file names without spaces
inputs=$(cd "$VENDOR" && checksums $SOURCES $WHEELS $PYTHON $NINJA $TOOL_ARCHIVES &&
    cd "$HERE" && checksums ./* && compiler) ||
    fail "$VENDOR isn't complete"
if [ "$inputs" = "$(cat "$OUT/$STAMP" 2>/dev/null)" ]; then
    echo "build.sh: $OUT is up to date"
    exit 0
fi

# Only what this script makes in the work dir.
clean() {
    for folder in src build prefix tools log python tmp; do
        rm -rf "${WORK:?}/${folder:?}"
    done
}
clean
mkdir -p "$SRC" "$BUILD" "$PREFIX/lib/pkgconfig" "$PREFIX/include" "$TOOLS/bin" "$LOG" "$WORK/tmp"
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
"$PY" -m zipfile -e "$VENDOR/$NINJA" "$TOOLS/bin"
chmod +x "$TOOLS/bin/ninja"
ln -s "$PY" "$TOOLS/bin/python3"
export PATH="$TOOLS/bin:$PATH"

# Only what is built here is found, never the build machine's libraries.
export PKG_CONFIG="$TOOLS/bin/pkgconf" PKG_CONFIG_LIBDIR="$PREFIX/lib/pkgconfig"
describe() { # package version [line...]: tells pkg-config of a library that has no description
    package=$1 version=$2
    shift 2
    printf '%s\n' "Name: $package" "Description: $package" "Version: $version" "$@" \
        >"$PREFIX/lib/pkgconfig/$package.pc"
}

prepare

autotools() ( # name [configure option...]
    cd "$SRC/$1" && shift &&
        ./configure --prefix="$PREFIX" --disable-shared --enable-static $AUTOTOOLS_OPTIONS "$@" &&
        make -j"$JOBS" && make install
)
meson() ( # name [meson option...]
    name=$1 && shift &&
        "$PY" -m mesonbuild.mesonmain setup "$BUILD/$name" "$SRC/$name" --prefix="$PREFIX" \
            --libdir=lib --buildtype=release --default-library=static --wrap-mode=nodownload \
            $MESON_OPTIONS "$@" &&
        ninja -C "$BUILD/$name" -j"$JOBS" install
)
# The one tool that runs on the build machine itself, whatever the rest is built for.
pkgconf() (
    cd "$SRC/pkgconf" && CC=$BUILD_CC ./configure --prefix="$TOOLS" --disable-shared &&
        make -j"$JOBS" && make install
)

# glib takes this small replacement of gettext's libintl from its subprojects folder, under the
# name it gives there.
INTL=$SRC/glib/subprojects/$(
    sed -n 's/^directory *= *//p' "$SRC/glib/subprojects/proxy-libintl.wrap")
mv "$SRC/proxy-libintl" "$INTL"
# QEMU's release has only a reference to this one's repository.
mv "$SRC/dtc" "$SRC/qemu/subprojects/dtc"

step pkgconf pkgconf
step zlib zlib
for library in pcre2 libpng; do
    step "$library" autotools "$library"
done
# QEMU needs only glib itself and gmodule. The rest is most of the work, takes another library, and
# doesn't compile with Zig's Windows headers. The compilers here need no libatomic, but glib would
# take the build machine's.
sed -i.orig -E \
    -e "/^subdir\('(gobject|gthread|gio|girepository|fuzzing|docs\/reference)'\)/d" \
    -e '/^libffi_dep = /d' -e 's/^if cc.links\(libatomic_test_code.*/if false/' \
    "$SRC/glib/meson.build"
step glib meson glib --default-library="$GLIB_LIBRARY" -Dtests=false -Dintrospection=disabled
step pixman meson pixman -Dtests=disabled -Ddemos=disabled
# It asks for iconv on Windows, for static glibs that need it. This glib has its own there.
sed -i.orig "/dependency('iconv'/d" "$SRC/libslirp/meson.build"
step libslirp meson libslirp
# QEMU uses only usbredir's protocol parser. The part that isn't used, but built all the same,
# compiles against libusb's header.
mkdir "$PREFIX/include/libusb-1.0"
cp "$SRC/libusb/libusb/libusb.h" "$PREFIX/include/libusb-1.0/"
describe libusb-1.0 1.0.30 "Cflags: -I$PREFIX/include/libusb-1.0"
step usbredir meson usbredir -Dtools=disabled -Dtests=disabled
build_libraries

# QEMU opens a `stream` network's port in the background and marks it as unconnected only after that.
# A packet for it that comes earlier, as when somebody connects to a forwarded port meanwhile, would
# go to a connection that isn't there, and crash QEMU. So it is unconnected from the start.
sed -i.orig 's/^    d->listen_ioc = QIO_CHANNEL(listen_sioc);/    d->nc.link_down = true;&/' \
    "$SRC/qemu/net/stream.c"
[ "$(grep -c 'nc.link_down = true;' "$SRC/qemu/net/stream.c")" = 3 ] ||
    fail "net/stream.c has changed; does it still need this?"

# It reads and writes the card in larger pieces (the patches say why). The ceiling keeps git from
# taking a repository around the work dir for this tree's own.
for patch in sd-read-ahead.patch sd-write-pieces.patch; do
    (cd "$SRC/qemu" && GIT_CEILING_DIRECTORIES="$SRC" git apply "$HERE/$patch") ||
        fail "$patch doesn't apply"
done

# QEMU has to link what the static libraries need as well.
printf '#!/bin/sh\nexec "%s" --static "$@"\n' "$PKG_CONFIG" >"$TOOLS/bin/pkgconf-static"
chmod +x "$TOOLS/bin/pkgconf-static"
qemu() (
    mkdir "$BUILD/qemu" && cd "$BUILD/qemu" &&
        # QEMU finds its data relative to the program: share/ beside it. Nothing is installed in
        # the prefix itself.
        PKG_CONFIG="$TOOLS/bin/pkgconf-static" "$SRC/qemu/configure" --python="$PY" \
            --prefix=/qemu --bindir=/qemu --datadir=/qemu --libdir=/qemu --with-suffix=share \
            --without-default-features --disable-download --disable-docs --disable-debug-info \
            --disable-werror --enable-fdt=internal --enable-hmp --enable-pixman --enable-png \
            --enable-slirp --enable-tcg --enable-usb-redir --enable-vnc $QEMU_OPTIONS &&
        ninja -j"$JOBS"
)
step qemu qemu

rm -rf "${NEW:?}"
mkdir -p "$NEW/share" "$NEW/licenses"
cp -R "$SRC/qemu/pc-bios/keymaps" "$NEW/share/"
for rom in $ROMS; do
    cp "$SRC/qemu/pc-bios/$rom" "$NEW/share/"
done
cp "$SRC/qemu/COPYING" "$SRC/qemu/COPYING.LIB" "$NEW/"
licence() { # library file...
    mkdir -p "$NEW/licenses/$1"
    (cd "$NEW/licenses/$1" && shift && cp "$@" .)
}
licence dtc "$SRC/qemu/subprojects/dtc/README.license"
licence glib "$SRC/glib/COPYING"
licence libpng "$SRC/libpng/LICENSE"
licence libslirp "$SRC/libslirp/COPYRIGHT"
licence pcre2 "$SRC/pcre2/LICENCE.md"
licence pixman "$SRC/pixman/COPYING"
licence proxy-libintl "$INTL/COPYING"
licence usbredir "$SRC/usbredir/COPYING.LIB"

# What the machine uses of every system's QEMU (see crates/nac-emu).
DEVICES="emmc qemu-xhci sdhci-pci usb-redir virtconsole virtio-blk-pci virtio-gpu-pci
    virtio-net-pci virtio-rng-pci virtio-serial-pci virtio-sound-pci virtserialport"
offers() { # option name...
    option=$1
    shift
    offered=$("$NEW/$PROGRAM" -M none "$option" help 2>&1) || fail "QEMU doesn't run: $offered"
    for wanted; do
        printf '%s\n' "$offered" | grep -q -w -e "$wanted" || fail "QEMU has no $option $wanted"
    done
}
finish
# The app's SSH switch needs it. It is there only with --enable-hmp.
grep -q -a -F human-monitor-command "$NEW/$PROGRAM" || fail "QEMU has no human-monitor-command"

printf '%s\n' "$inputs" >"$NEW/$STAMP"
rm -rf "${OUT:?}"
mv "$NEW" "$OUT"
clean
echo "build.sh: $OUT is ready"
