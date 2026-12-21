# Sourced by the build scripts of everything that runs on the guest kernel. They compile natively
# (the kernel also with a cross compiler), so what they build is what their compiler targets.

# The architecture to build for, x86_64 or aarch64; by default, this machine's.
GUEST_ARCH=${GUEST_ARCH:-$(uname -m)}

# require_compiler <compiler>: ends the script unless the compiler targets GUEST_ARCH.
require_compiler() {
    case "$GUEST_ARCH" in
        x86_64|aarch64) ;;
        *) echo "build.sh: unknown architecture $GUEST_ARCH (x86_64 or aarch64)" >&2; exit 2 ;;
    esac
    target=$("$1" -dumpmachine) || { echo "build.sh: can't run the compiler $1" >&2; exit 1; }
    case "$target" in
        "$GUEST_ARCH"-*) ;;
        *) echo "build.sh: GUEST_ARCH is $GUEST_ARCH, but $1 compiles for $target" >&2; exit 2 ;;
    esac
}
