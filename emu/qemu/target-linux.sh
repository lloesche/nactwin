# QEMU for x86-64 Linux: KVM, the host's GPU through virglrenderer, and sound through PipeWire,
# PulseAudio or ALSA.
#
# It runs on every distribution with glibc 2.28 (2018) or later. What the program can't do without
# is linked into it or in lib/ beside it. Graphics and sound have to use the system's own
# libraries, which belong to its drivers and sound server, so the parts of QEMU that need them are
# modules in share/, loaded when the machine uses them: a system without PipeWire, say, only
# lacks that sound driver.

. "$HERE/zig.sh"
GLIBC=2.28
MODULES="audio-alsa audio-pa audio-pipewire hw-display-virtio-gpu hw-display-virtio-gpu-gl
    hw-display-virtio-gpu-pci hw-display-virtio-gpu-pci-gl hw-usb-redirect ui-egl-headless
    ui-opengl"
PROGRAM=qemu-system-x86_64
SOURCES="$SOURCES alsa-lib.tar.bz2 libdrm.tar.xz pipewire.tar.gz pulseaudio.tar.xz"
# The modules and the program share one glib.
GLIB_LIBRARY=shared
QEMU_OPTIONS="$QEMU_OPTIONS --enable-kvm --enable-modules --enable-attr --enable-virtfs
    --enable-alsa --enable-pa --enable-pipewire"
# Where the program and the modules find lib/.
QEMU_OPTIONS="$QEMU_OPTIONS --extra-ldflags=-Wl,-rpath,\$ORIGIN/lib:\$ORIGIN/../lib"

prepare() {
    prepare_zig "x86_64-linux-gnu.$GLIBC"
    # The shared folder, which QEMU doesn't have on Windows.
    echo CONFIG_VIRTIO_9P=y >>"$DEVICE_LIST"
}

# Stands in for a library of the system when linking: headers and a description come from its
# release, and its code from the system QEMU runs on. All it has is the names of the functions,
# taken from its headers; that some of the names are no functions doesn't matter.
system_library() { # package version soname function-prefix header-or-folder [line...]
    package=$1 version=$2 soname=$3 prefix=$4 headers=$5
    shift 5
    link=${soname%.so.*}
    grep -rhow "${prefix}[a-z0-9_]*" "$PREFIX/include/$headers" | sort -u |
        sed 's/.*/void &(void) {}/' >"$TOOLS/$link.c" &&
        "$CC" -shared -fno-builtin -Wl,-soname,"$soname" -o "$PREFIX/lib/$link.so" \
            "$TOOLS/$link.c" &&
        describe "$package" "$version" "Libs: -L$PREFIX/lib -l${link#lib}" \
            "Cflags: -I$PREFIX/include -D_REENTRANT" "$@"
}
# Fills in what a header's template leaves open.
template() { # file name=value...
    script=
    file=$1
    shift
    for value; do
        script="$script;s/@${value%%=*}@/${value#*=}/g"
    done
    sed "${script#;}" "$file"
}
alsa_library() (
    cd "$SRC/alsa-lib" && ./configure --host=x86_64-linux-gnu --prefix="$PREFIX" &&
        make -C include install &&
        system_library alsa "$(cat version)" libasound.so.2 snd_ alsa
)
system_libraries() {
    include=$PREFIX/include
    cp "$SRC/mesa/src/gbm/main/gbm.h" "$include/" &&
        system_library gbm "$(cat "$SRC/mesa/VERSION")" libgbm.so.1 gbm_ gbm.h &&
        cp -R "$SRC/pulseaudio/src/pulse" "$include/" &&
        template "$include/pulse/version.h.in" PA_MAJOR=17 PA_MINOR=0 PA_API_VERSION=12 \
            PA_PROTOCOL_VERSION=35 >"$include/pulse/version.h" &&
        system_library libpulse 17.0 libpulse.so.0 pa_ pulse &&
        cp -R "$SRC/pipewire/spa/include/spa" "$SRC/pipewire/src/pipewire" "$include/" &&
        template "$include/pipewire/version.h.in" PIPEWIRE_VERSION_MAJOR=1 \
            PIPEWIRE_VERSION_MINOR=0 PIPEWIRE_VERSION_MICRO=9 'PIPEWIRE_API_VERSION="0.3"' \
            >"$include/pipewire/version.h" &&
        describe libspa-0.2 1.0.9 "Cflags: -I$include -D_REENTRANT" &&
        system_library libpipewire-0.3 1.0.9 libpipewire-0.3.so.0 pw_ pipewire \
            "Requires: libspa-0.2"
}

build_libraries() {
    step egl-headers egl_headers
    step alsa-lib alsa_library
    step system-libraries system_libraries
    step libdrm meson libdrm -Dintel=disabled -Dradeon=disabled -Damdgpu=disabled \
        -Dnouveau=disabled -Dvmwgfx=disabled -Dcairo-tests=disabled -Dman-pages=disabled \
        -Dvalgrind=disabled -Dudev=false -Dtests=false
    # Several modules use OpenGL through one libepoxy.
    step libepoxy meson libepoxy --default-library=shared -Degl=yes -Dglx=no -Dx11=false \
        -Dtests=false
    step virglrenderer virglrenderer
}

finish() {
    mkdir "$NEW/lib"
    # Installing leaves lib/ as the only place where libraries are looked for.
    step install env DESTDIR="$BUILD/installed" ninja -C "$BUILD/qemu" install
    cp "$BUILD/installed/qemu/$PROGRAM" "$NEW/"
    for module in $MODULES; do
        cp "$BUILD/installed/qemu/share/$module.so" "$NEW/share/"
    done
    for library in libepoxy.so.0 libglib-2.0.so.0 libgmodule-2.0.so.0; do
        cp -L "$PREFIX/lib/$library" "$NEW/lib/"
    done
    x86_licences
    # Its licence is only in its sources.
    licence libdrm "$SRC/libdrm/xf86drm.c"

    # Only glibc, lib/, and in the modules the system's graphics and sound.
    glibc="libc.so.6 libm.so.6 libpthread.so.0 libdl.so.2 librt.so.1 libutil.so.1
        ld-linux-x86-64.so.2"
    ours=$(cd "$NEW/lib" && ls)
    needs_only "$NEW/$PROGRAM" $glibc $ours
    for library in $ours; do
        needs_only "$NEW/lib/$library" $glibc $ours
    done
    for module in $MODULES; do
        needs_only "$NEW/share/$module.so" $glibc $ours \
            libasound.so.2 libgbm.so.1 libpipewire-0.3.so.0 libpulse.so.0
    done
    # What the system's libraries are for can't be asked of QEMU here: this one may lack them. It
    # is in the modules above.
    offers -accel kvm
    offers -netdev hubport stream user
    offers -device $DEVICES virtio-9p-pci
}
