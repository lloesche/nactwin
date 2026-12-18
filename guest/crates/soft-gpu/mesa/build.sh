#!/bin/sh
# Builds the soft-gpu component's renderer: Mesa (EGL on the surfaceless platform, OpenGL ES 1
# and 2, the softpipe software driver) for the head unit's userland (ARMv7, soft-float EABI,
# EGLIBC 2.11), with Zig as the cross compiler: it links against the C library of a chosen glibc
# version and brings its own C++ library, linked statically.
#
#   build.sh <zig> <work dir> <payload dir>
#
# Needs meson, ninja, Python with Mako, bison and flex, and an objcopy for ARM ELF files
# ($OBJCOPY, default arm-linux-gnu-objcopy from the ARM cross binutils; Zig's can't).
#
# Sources are fetched into <work dir>/src and checked against the checksums below (of the
# releases as signed by their maintainers). The result is a payload tree for the guest:
#   <payload dir>/usr/lib/soft-gpu/   Mesa's EGL (libEGL_mesa.so.1), GL dispatch and driver
#   <payload dir>/usr/lib/libGLESv2.so.2, libGLESv1_CM.so.1
#                                     Mesa's GLES libraries, in place of Vivante's (which call
#                                     into Vivante's EGL)
# The component's own libEGL.so.1 (the Rust crate) loads Mesa's EGL from /usr/lib/soft-gpu.
set -eu

ZIG=$(realpath "$1")
WORK=$(mkdir -p "$2" && realpath "$2")
PAYLOAD=$(mkdir -p "$3" && realpath "$3")
# The payload's usr/ is replaced below: never a top-level directory.
case "$PAYLOAD" in /|/usr|"$WORK") echo "build.sh: unsafe payload dir $PAYLOAD" >&2; exit 2 ;; esac
HERE=$(cd "$(dirname "$0")" && pwd)
OBJCOPY=${OBJCOPY:-arm-linux-gnu-objcopy}
LOADER_FIX=$(realpath "$HERE/../../../link/eglibc-2.11.ld")
COMPAT=$HERE/eglibc-2.11-compat.h

MESA=mesa-24.3.4
MESA_URL=https://archive.mesa3d.org/$MESA.tar.xz
MESA_SHA256=e641ae27191d387599219694560d221b7feaa91c900bcec46bf444218ed66025
LIBDRM=libdrm-2.4.124
LIBDRM_URL=https://dri.freedesktop.org/libdrm/$LIBDRM.tar.xz
LIBDRM_SHA256=ac36293f61ca4aafaf4b16a2a7afff312aa4f5c37c9fbd797de9e3c0863ca379

# The head unit: ARMv7 (Cortex-A9), soft-float EABI, EGLIBC 2.11.
TARGET=arm-linux-gnueabi.2.11
CPU=cortex_a9
# Where Mesa lives in the guest; Mesa's GLES libraries find their dispatch library there.
GUEST_DIR=/usr/lib/soft-gpu

# The source tree of release <name>, unpacked from its tarball once that checks out. A tree is
# only used when its stamp names the expected checksum: an interrupted download or unpack is
# never mistaken for a complete one.
fetch() { # name url sha256
    src=$WORK/src
    mkdir -p "$src"
    [ "$(cat "$src/$1.unpacked" 2>/dev/null)" = "$3" ] && return
    if ! echo "$3  $src/$1.tar.xz" | sha256sum -c --quiet - 2>/dev/null; then
        curl -sSfL "$2" -o "$src/$1.tar.xz.part"
        echo "$3  $src/$1.tar.xz.part" | sha256sum -c --quiet -
        mv "$src/$1.tar.xz.part" "$src/$1.tar.xz"
    fi
    rm -rf "$src/$1" "$src/$1.unpacking"
    mkdir "$src/$1.unpacking"
    tar xf "$src/$1.tar.xz" -C "$src/$1.unpacking"
    mv "$src/$1.unpacking/$1" "$src/$1"
    rmdir "$src/$1.unpacking"
    echo "$3" >"$src/$1.unpacked"
}

# What the builds depend on besides the sources: this script, the compat header, the
# generated toolchain and the compiler. When any changes, everything is rebuilt.
configuration() {
    { cat "$0" "$COMPAT" "$WORK/cross.ini" "$WORK/bin/"*; "$ZIG" version; } | sha256sum
}

# Zig as a compiler meson can call: one executable per tool. Mesa passes its symbol lists as
# two linker arguments (`-Wl,--version-script` and the file), a form Zig's driver doesn't
# take: the wrappers join them.
toolchain() {
    mkdir -p "$WORK/bin"
    for tool in cc c++; do
        cat >"$WORK/bin/$tool" <<EOF
#!/bin/sh
script=
for arg do
    shift
    if [ -n "\$script" ]; then
        set -- "\$@" "-Wl,--version-script=\$arg"
        script=
    elif [ "\$arg" = -Wl,--version-script ]; then
        script=1
    else
        set -- "\$@" "\$arg"
    fi
done
exec "$ZIG" $tool -target $TARGET -mcpu=$CPU "\$@"
EOF
    done
    for tool in ar ranlib; do
        printf '#!/bin/sh\nexec "%s" %s "$@"\n' "$ZIG" "$tool" >"$WORK/bin/$tool"
    done
    chmod +x "$WORK/bin/"*
    # Every file sees the C library as 2.11 has it (see the compat header). No unwinding (Mesa's
    # C++ throws nothing): no unwind tables, and the head unit's loader needs the relocation
    # layout that the loader fix restores (see guest/link/). The current headers' C23 memchr
    # keeps its argument's const, which Mesa's older code doesn't expect: a warning, not an
    # error.
    cat >"$WORK/cross.ini" <<EOF
[binaries]
c = '$WORK/bin/cc'
cpp = '$WORK/bin/c++'
ar = '$WORK/bin/ar'
ranlib = '$WORK/bin/ranlib'
pkg-config = 'pkg-config'

[built-in options]
c_args = ['-include', '$COMPAT', '-fno-unwind-tables', '-fno-asynchronous-unwind-tables', '-Wno-error=incompatible-pointer-types-discards-qualifiers']
cpp_args = ['-include', '$COMPAT', '-fno-unwind-tables', '-fno-asynchronous-unwind-tables']
c_link_args = ['-Wl,-rpath,$GUEST_DIR', '-Wl,--hash-style=sysv', '-Wl,-T,$LOADER_FIX']
cpp_link_args = ['-Wl,-rpath,$GUEST_DIR', '-Wl,--hash-style=sysv', '-Wl,-T,$LOADER_FIX']

[properties]
needs_exe_wrapper = true

[host_machine]
system = 'linux'
cpu_family = 'arm'
cpu = 'armv7'
endian = 'little'
EOF
}

fetch "$LIBDRM" "$LIBDRM_URL" "$LIBDRM_SHA256"
fetch "$MESA" "$MESA_URL" "$MESA_SHA256"
toolchain
# The stamp says how the build directories are configured (not whether a build succeeded): an
# interrupted build resumes where it stopped.
if [ "$(configuration)" != "$(cat "$WORK/configuration" 2>/dev/null)" ]; then
    rm -rf "$WORK/build-libdrm" "$WORK/deps" "$WORK/build-mesa"
    configuration >"$WORK/configuration"
fi

export ZIG_GLOBAL_CACHE_DIR="$WORK/zig-cache" ZIG_LOCAL_CACHE_DIR="$WORK/zig-cache"
# Only what is built here is found by pkg-config, never the build machine's libraries.
export PKG_CONFIG_LIBDIR="$WORK/deps/lib/pkgconfig"
unset PKG_CONFIG_PATH

# libdrm: Mesa's EGL enumerates devices with it; a static core library is all it needs.
if [ ! -f "$WORK/deps/lib/libdrm.a" ]; then
    rm -rf "$WORK/build-libdrm"
    meson setup "$WORK/build-libdrm" "$WORK/src/$LIBDRM" --cross-file "$WORK/cross.ini" \
        --prefix="$WORK/deps" --libdir=lib --buildtype=release -Ddefault_library=static \
        -Dintel=disabled -Dradeon=disabled -Damdgpu=disabled -Dnouveau=disabled \
        -Dvmwgfx=disabled -Domap=disabled -Dexynos=disabled -Dfreedreno=disabled \
        -Dtegra=disabled -Dvc4=disabled -Detnaviv=disabled -Dcairo-tests=disabled \
        -Dman-pages=disabled -Dvalgrind=disabled -Dudev=false -Dtests=false
    ninja -C "$WORK/build-libdrm" install
fi

if [ ! -f "$WORK/build-mesa/build.ninja" ]; then
    rm -rf "$WORK/build-mesa"
    meson setup "$WORK/build-mesa" "$WORK/src/$MESA" \
    --cross-file "$WORK/cross.ini" --prefix=/usr --libdir="lib/soft-gpu" \
    --buildtype=release -Db_ndebug=true -Dcpp_eh=none \
    -Dplatforms=[] -Degl=enabled -Dgles1=enabled -Dgles2=enabled -Dopengl=false \
    -Dglx=disabled -Dgbm=disabled -Dglvnd=disabled -Dosmesa=false -Dshared-glapi=enabled \
    -Degl-lib-suffix=_mesa -Dgallium-drivers=softpipe -Dvulkan-drivers=[] \
    -Dllvm=disabled -Ddraw-use-llvm=false -Dshader-cache=disabled -Dzlib=disabled \
    -Dzstd=disabled -Dexpat=disabled -Dxmlconfig=disabled -Dvalgrind=disabled \
    -Dlibunwind=disabled -Dlmsensors=disabled -Dbuild-tests=false -Dperfetto=false \
    -Dandroid-libbacktrace=disabled -Dgallium-va=disabled -Dgallium-vdpau=disabled \
    -Dgallium-xa=disabled -Dgallium-nine=false -Dgallium-opencl=disabled \
    -Dgallium-rusticl=false -Dvideo-codecs=[] -Dtools=[]
fi
ninja -C "$WORK/build-mesa"
rm -rf "$WORK/stage"
DESTDIR="$WORK/stage" ninja -C "$WORK/build-mesa" install

# The payload: every library under its soname, as a plain file (payloads have no symlinks),
# without debug information (the build tree keeps it).
rm -rf "$PAYLOAD/usr"
mkdir -p "$PAYLOAD$GUEST_DIR"
for library in "$WORK/stage$GUEST_DIR"/*.so*; do
    [ -L "$library" ] && continue
    soname=$(readelf -d "$library" | sed -n 's/.*(SONAME).*\[\(.*\)\]/\1/p')
    "$OBJCOPY" --strip-debug "$library" "$PAYLOAD$GUEST_DIR/${soname:-$(basename "$library")}"
done
for library in libGLESv1_CM.so.1 libGLESv2.so.2; do
    mv "$PAYLOAD$GUEST_DIR/$library" "$PAYLOAD/usr/lib/$library"
done
find "$PAYLOAD" -type f | sort
