# QEMU for x86-64 Windows 10 and later: the Windows Hypervisor Platform, DirectSound, and the
# host's GPU through virglrenderer and ANGLE, which translates OpenGL ES to Direct3D 11.
#
# Everything is linked into the program but libepoxy, which needs to be told of every thread, as
# only a DLL is, and ANGLE with its two libraries. ANGLE is part of Chromium and takes Chromium's
# build system, so it is MSYS2's build.

. "$HERE/zig.sh"
PROGRAM=qemu-system-x86_64.exe
ANGLE_LIBRARIES="libEGL.dll libGLESv2.dll libc++.dll zlib1.dll"
ANGLE="angle-windows.pkg.tar.zst libcxx-windows.pkg.tar.zst zlib-windows.pkg.tar.zst"
TOOL_ARCHIVES="$TOOL_ARCHIVES $ANGLE"
AUTOTOOLS_OPTIONS="$AUTOTOOLS_OPTIONS --host=x86_64-w64-mingw32"
MESON_OPTIONS="$MESON_OPTIONS --cross-file=$TOOLS/windows.ini"
QEMU_OPTIONS="$QEMU_OPTIONS --cross-prefix=x86_64-w64-mingw32- --host-cc=$BUILD_CC
    --enable-whpx --enable-dsound"
# libslirp's header takes the library for a DLL otherwise. And meson lets Zig link a program with
# functions missing, as DLLs may be.
QEMU_OPTIONS="$QEMU_OPTIONS --extra-cflags=-DLIBSLIRP_STATIC
    --extra-ldflags=-Wl,--no-allow-shlib-undefined --extra-ldflags=-L$PREFIX/lib"

prepare() {
    prepare_zig x86_64-windows-gnu
    zig_windres
    cat >"$TOOLS/windows.ini" <<END
[binaries]
c = '$CC'
cpp = '$CXX'
ar = '$AR'
ranlib = '$RANLIB'
windres = '$WINDRES'
pkg-config = '$PKG_CONFIG'

[host_machine]
system = 'windows'
cpu_family = 'x86_64'
cpu = 'x86_64'
endian = 'little'
END
    import_library pathcch api-ms-win-core-path-l1-1-0
    import_library synchronization api-ms-win-core-synch-l1-2-0
    unpack_angle
    # QEMU asks for clang's own linker by name. Zig's driver runs the same one.
    sed -i "s/get_linker_id() != 'ld.lld'/get_linker_id() != 'ld.zigcc'/" "$SRC/qemu/meson.build"
}

# Zig has a resource compiler, but not with windres' options.
zig_windres() {
    export WINDRES="$TOOLS/target/windres"
    cat >"$WINDRES" <<END
#!/bin/sh
[ "\$1" != --version ] || { echo "GNU windres (Zig)"; exit 0; }
options= input= output=
while [ "\$#" -gt 0 ]; do
    case "\$1" in
        -I|-D) options="\$options \$1 \$2"; shift ;;
        -I*|-D*) options="\$options \$1" ;;
        -o) output=\$2; shift ;;
        -i) input=\$2; shift ;;
        -*) ;;
        *) if [ -z "\$input" ]; then input=\$1; else output=\$1; fi ;;
    esac
    shift
done
exec "$ZIG" rc /:output-format coff /:target x86_64 \$options -- "\$input" "\$output"
END
    chmod +x "$WINDRES"
}

# Zig has the lists of these DLLs' functions, but not under the names mingw-w64 gives the libraries.
import_library() { # name dll
    "$ZIG" dlltool -m i386:x86-64 -D "$2.dll" -d "$TOOLS/zig/lib/libc/mingw/lib-common/$2.def" \
        -l "$PREFIX/lib/lib$1.a"
}

unpack_angle() {
    for archive in $ANGLE; do
        mkdir -p "$TOOLS/angle"
        tar xf "$VENDOR/$archive" -C "$TOOLS/angle" clang64
    done
}

build_libraries() {
    step egl-headers egl_headers
    cp "$TOOLS/angle/clang64/include/EGL/"* "$PREFIX/include/EGL/"
    step libepoxy meson libepoxy --default-library=shared -Degl=yes -Dtests=false
    # A header virglrenderer includes on every system but Linux, without needing it on Windows.
    mkdir -p "$PREFIX/include/sys"
    : >"$PREFIX/include/sys/ioccom.h"
    step virglrenderer virglrenderer
}

finish() {
    angle=$TOOLS/angle/clang64
    cp "$BUILD/qemu/$PROGRAM" "$PREFIX/bin/libepoxy-0.dll" "$NEW/"
    for library in $ANGLE_LIBRARIES; do
        cp "$angle/bin/$library" "$NEW/"
    done
    x86_licences
    # The C runtime's part that is linked into every program.
    licence mingw-w64 "$TOOLS/zig/lib/libc/mingw/COPYING"
    licence angle "$angle/share/licenses/angleproject/LICENSE"
    licence libc++ "$angle/share/licenses/libc++-runtime/LICENSE"

    # Only what every Windows has, and the libraries beside the program.
    for file in "$NEW/$PROGRAM" "$NEW"/*.dll; do
        needs_only "$file" 'api-ms-win-*.dll' ADVAPI32.dll CFGMGR32.dll GDI32.dll IPHLPAPI.DLL \
            KERNEL32.dll SHELL32.dll USER32.dll WINMM.dll WS2_32.dll d3d9.dll dxgi.dll \
            ole32.dll libepoxy-0.dll $ANGLE_LIBRARIES
    done
    # The program doesn't run here, so its parts can't be asked for: their names have to be in it.
    strings -a "$NEW/$PROGRAM" >"$TOOLS/names"
    for wanted in whpx-accel egl-headless virtio-gpu-gl-pci $DEVICES "-audiodev dsound,"; do
        grep -q -F -e "$wanted" "$TOOLS/names" || fail "QEMU has no $wanted"
    done
}
