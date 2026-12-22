# QEMU for macOS on Apple silicon: Apple's hypervisor, Core Audio, and no OpenGL. There is no
# ready-made build to use instead: QEMU publishes only sources, and Homebrew's build has no
# usb-redir and works only where Homebrew is installed.
#
# The program is signed ad hoc with the entitlement macOS wants for using its hypervisor. All
# libraries are linked into it, so it needs nothing but macOS itself, 15 or later.
#
# The build machine needs macOS 15 or later and Apple's command line tools (xcode-select
# --install), no Homebrew.

[ "$(uname -sm)" = "Darwin arm64" ] || fail "this builds on Apple silicon Macs only"
xcrun --find clang >/dev/null 2>&1 ||
    fail "Apple's command line tools are missing: run xcode-select --install"
# The first release whose hypervisor has the machine's interrupt controller.
export MACOSX_DEPLOYMENT_TARGET=15.0

PYTHON=python-macos.tar.gz
NINJA=ninja-macos.zip
TOOL_ARCHIVES=
JOBS=${JOBS:-$(sysctl -n hw.ncpu)}
BUILD_CC=cc
PROGRAM=qemu-system-aarch64
ROMS=efi-virtio.rom
QEMU_OPTIONS="--target-list=aarch64-softmmu --enable-hvf --enable-coreaudio
    --enable-virtfs"

checksums() { shasum -a 256 "$@"; }
compiler() {
    xcrun clang --version
    echo "SDK $(xcrun --show-sdk-version)"
}
prepare() { :; } # the compiler is the system's
build_libraries() { :; }

# macOS has zlib, but no description of it for pkg-config, which libpng's asks for.
zlib() {
    describe zlib "$(sed -n 's/^#define ZLIB_VERSION "\(.*\)"$/\1/p' \
        "$(xcrun --show-sdk-path)/usr/include/zlib.h")" "Libs: -lz"
}

finish() {
    # Its content alone, which has the signature in it. The icon QEMU's build attaches as a
    # resource fork would be lost in archives anyway.
    cat "$BUILD/qemu/$PROGRAM" >"$NEW/$PROGRAM"
    chmod 755 "$NEW/$PROGRAM"

    foreign=$(otool -L "$NEW/$PROGRAM" | sed -e 1d -e 's/ (.*//' -e 's/^[[:space:]]*//' |
        grep -v -e '^/usr/lib/' -e '^/System/Library/' || true)
    [ -z "$foreign" ] || fail "QEMU needs libraries macOS doesn't have: $foreign"
    codesign --verify "$NEW/$PROGRAM" || fail "QEMU's signature is broken"
    codesign -d --entitlements - --xml "$NEW/$PROGRAM" 2>/dev/null |
        grep -q com.apple.security.hypervisor || fail "QEMU lacks the hypervisor entitlement"
    offers -accel hvf
    offers -audiodev coreaudio
    offers -netdev hubport stream user
    offers -device $DEVICES virtio-9p-pci
}
