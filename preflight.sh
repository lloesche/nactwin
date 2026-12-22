#!/bin/sh
# Checks, before `make` builds anything, that everything the build can't fetch by itself is there,
# and names all that is missing at once, with the commands that install it.
#
#   preflight.sh <build>...      the builds of emu/check-tools.sh that will run
#
# On Windows these run in WSL, in the distribution $KERNEL_WSL or the default one. $RUST_TARGETS
# are the Rust targets the guest's code is built for, if it isn't taken from the folder
# $GUEST_PREBUILT (the Makefile sets all three). It only looks and never installs anything.
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
PREBUILT=${GUEST_PREBUILT:-}
RUST=$(cat "$HERE/rust-version")
# rustup would install a toolchain that is configured but absent: that is up to the user.
export RUSTUP_AUTO_INSTALL=0

failed=
missing() { # what how...
    failed=1
    echo "Missing: $1" >&2
    shift
    printf '    %s\n' "$@" >&2
}
# MSYS's shells would rewrite WSL's paths as Windows ones. Without WSL, Windows' stand-in for it
# offers to install it and waits for a key: it gets no input.
in_wsl() {
    WSL_UTF8=1 MSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*' \
        wsl ${KERNEL_WSL:+-d "$KERNEL_WSL"} --exec "$@" </dev/null
}
windows=
[ "${OS:-}" = Windows_NT ] && windows=1

case $HERE in
    *[[:space:]]*) missing "a path without spaces (this is $HERE)" "move the repository" ;;
esac

toolchain=$RUST
[ -z "$windows" ] || toolchain=$RUST-x86_64-pc-windows-gnu
if ! command -v rustc >/dev/null || ! command -v cargo >/dev/null; then
    missing "Rust (rustc and cargo on PATH)" \
        "install rustup from https://rustup.rs" \
        "in MSYS2's shell, also: export PATH=\"\$PATH:\$(cygpath -u \"\$USERPROFILE\")/.cargo/bin\""
else
    about=$(rustc -vV 2>/dev/null || true)
    host=$(echo "$about" | sed -n 's/^host: //p')
    version=$(echo "$about" | sed -n 's/^release: //p')
    wrong=
    # A newer Rust will do.
    [ "$(printf '%s\n' "$RUST" "${version:-0}" | sort -V | head -n 1)" = "$RUST" ] || wrong=1
    [ -z "$windows" ] || [ "${host%-gnu}" != "$host" ] || wrong=1
    if [ -n "$wrong" ]; then
        missing "Rust $RUST or newer${windows:+, the GNU toolchain} (this is ${version:-none} for ${host:-no host})" \
            "rustup toolchain install $toolchain --profile minimal" \
            ${RUST_TARGETS:+"rustup target add $RUST_TARGETS --toolchain $toolchain"} \
            "rustup override set $toolchain"
    else
        absent=
        for target in $RUST_TARGETS; do
            [ -d "$(rustc --print target-libdir --target "$target")" ] || absent="$absent $target"
        done
        [ -z "$absent" ] || missing "Rust targets:$absent" "rustup target add$absent"
    fi
fi

if [ -n "$PREBUILT" ]; then
    absent=
    for file in "$GUEST_ARCH/kernel" "$GUEST_ARCH/qemu-arm" "$GUEST_ARCH/nac-init" armv7/libegl.so; do
        [ -f "$PREBUILT/$file" ] || absent="$absent $file"
    done
    [ -z "$absent" ] || missing "in $PREBUILT, the programs that run in the machine:$absent" \
        "unpack guest-aarch64.tar.xz and guest-armv7.tar.xz there, which the workflow" \
        "\"Guest aarch64\" on GitHub offers as artifacts"
fi

if [ -n "$windows" ]; then
    command -v gcc >/dev/null ||
        missing "MSYS2's GCC on PATH" \
            "pacman -S mingw-w64-ucrt-x86_64-gcc" "and use the shell \"MSYS2 UCRT64\""
    if [ $# -gt 0 ]; then
        if ! error=$(in_wsl true 2>&1); then
            missing "WSL with ${KERNEL_WSL:-a Linux distribution}, which builds the guest's Linux parts" \
                "wsl --install ${KERNEL_WSL:-FedoraLinux-42}" \
                "WSL says: $(echo "$error" | tr -d '\000\r' | tr -s '\n' ' ')"
        else
            script=$(in_wsl wslpath -u "$(cygpath -m "$HERE/emu/check-tools.sh")")
            in_wsl sh "$script" "$@" || failed=1
        fi
    fi
elif [ "$(uname -s)" = Darwin ]; then
    xcrun --find clang >/dev/null 2>&1 ||
        missing "Apple's command line tools" "xcode-select --install"
    [ $# -eq 0 ] || missing "GUEST_PREBUILT: macOS can't build what runs in the machine" \
        "remove the empty GUEST_PREBUILT from local.mk"
else
    sh "$HERE/emu/check-tools.sh" app "$@" || failed=1
fi

[ -z "$failed" ] || {
    echo "make: stopped before building anything; install what is missing and run it again" >&2
    exit 1
}
