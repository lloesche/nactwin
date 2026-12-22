# Zig as the compiler for x86-64 Linux and Windows, for target-linux.sh and target-windows.sh. One
# pinned archive has the compiler, the linker, and both systems' headers and C libraries: Zig
# links against the glibc of a chosen version, and has mingw-w64's headers and import libraries.
#
# The build machine needs x86-64 Linux and the tools emu/check-tools.sh lists.

[ "$(uname -sm)" = "Linux x86_64" ] || fail "this builds on x86-64 Linux only (on Windows, in WSL)"
sh "$HERE/../check-tools.sh" qemu

PYTHON=python-linux.tar.gz
NINJA=ninja-linux.zip
TOOL_ARCHIVES=zig.tar.xz
JOBS=${JOBS:-$(nproc)}
ZIG=$TOOLS/zig/zig
BUILD_CC=$TOOLS/build-machine/cc
export ZIG_GLOBAL_CACHE_DIR="$TOOLS/zig-cache" ZIG_LOCAL_CACHE_DIR="$TOOLS/zig-cache"

checksums() { sha256sum "$@"; }
compiler() { :; } # it is among the archives

# Zig's tools under the names that configure scripts and meson expect, in $TOOLS/<name>. Optimizing,
# Zig drops assertions, which QEMU doesn't allow: that is left to each project's own settings. Asked
# where libraries are, it names the build machine's folders, which meson would search.
zig_tools() { # name target
    mkdir -p "$TOOLS/$1"
    for tool in cc c++; do
        cat >"$TOOLS/$1/$tool" <<END
#!/bin/sh
case " \$* " in *" --print-search-dirs "*) echo "libraries: ="; exit 0 ;; esac
exec "$ZIG" $tool -target $2 -UNDEBUG "\$@"
END
    done
    for tool in ar ranlib; do
        printf '#!/bin/sh\nexec "%s" %s "$@"\n' "$ZIG" "$tool" >"$TOOLS/$1/$tool"
    done
    chmod +x "$TOOLS/$1/"*
}

# Unpacks Zig and makes it the compiler of everything that is built for the target.
prepare_zig() { # target
    unpack zig.tar.xz "$TOOLS/zig"
    zig_tools build-machine x86_64-linux-musl
    zig_tools target "$1"
    export CC="$TOOLS/target/cc" CXX="$TOOLS/target/c++" AR="$TOOLS/target/ar" \
        RANLIB="$TOOLS/target/ranlib"
    cp "$HERE/devices-x86_64.mak" "$DEVICE_LIST"
}

AUTOTOOLS_OPTIONS="CPPFLAGS=-I$PREFIX/include LDFLAGS=-L$PREFIX/lib"

# No symbols in the libraries beside the program.
MESON_OPTIONS=-Dc_link_args=-s

# The board for x86-64: only the devices listed there.
QEMU_OPTIONS="--target-list=x86_64-softmmu --without-default-devices
    --with-devices-x86_64=nactwin --enable-opengl --enable-virglrenderer --extra-ldflags=-s"
# Meson passes QEMU's long lists of symbols in files, and a long command line in another, but Zig
# reads no file named within a file: only a command line too long for Linux goes into one.
export MESON_RSP_THRESHOLD=130000
DEVICE_LIST=$SRC/qemu/configs/devices/x86_64-softmmu/nactwin.mak
ROMS="bios-256k.bin efi-virtio.rom kvmvapic.bin linuxboot_dma.bin"
# virglrenderer's build scripts need the YAML package.
WHEELS="$WHEELS python-yaml-linux.whl"
SOURCES="$SOURCES libepoxy.tar.gz mesa.tar.xz virglrenderer.tar.bz2 zlib.tar.gz"
zlib() (
    cd "$SRC/zlib" && ./configure --prefix="$PREFIX" --static && make -j"$JOBS" libz.a &&
        make install
)
# EGL needs only headers, of which Mesa has a copy: libepoxy loads the library itself.
egl_headers() {
    cp -R "$SRC/mesa/include/EGL" "$SRC/mesa/include/KHR" "$PREFIX/include/" &&
        describe egl 1.5 "Cflags: -I$PREFIX/include -DEGL_NO_X11"
}
# virglrenderer makes errors of two warnings that current compilers and headers give it (C23's
# memchr keeps its argument's const; an empty parameter list is no prototype).
virglrenderer() {
    meson virglrenderer -Dplatforms=egl \
        "-Dc_args=-Wno-error=incompatible-pointer-types-discards-qualifiers
            -Wno-error=strict-prototypes"
}
# Fails if a program or library needs libraries that match none of the patterns.
needs_only() { # file pattern...
    file=$1
    shift
    headers=$(objdump -p "$file") || fail "objdump doesn't read $file"
    for library in $(printf '%s\n' "$headers" |
        sed -n -e 's/^ *NEEDED *//p' -e 's/^.*DLL Name: *//p'); do
        for pattern; do
            # shellcheck disable=SC2254 # it is a pattern
            case "$library" in $pattern) continue 2 ;; esac
        done
        fail "$(basename "$file") needs $library"
    done
}
x86_licences() {
    licence libepoxy "$SRC/libepoxy/COPYING"
    licence virglrenderer "$SRC/virglrenderer/COPYING"
    licence zlib "$SRC/zlib/LICENSE"
    licence seabios "$SRC/qemu/roms/seabios/COPYING" "$SRC/qemu/roms/seabios/COPYING.LESSER"
    licence ipxe "$SRC/qemu/roms/ipxe/COPYING" "$SRC/qemu/roms/ipxe/COPYING.GPLv2"
}
