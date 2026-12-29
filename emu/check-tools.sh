#!/bin/sh
# Checks that this Linux system (on Windows, the WSL distribution) has what the builds need, and
# names everything that is missing at once, with Fedora's packages for it.
#
#   check-tools.sh (kernel | qemu-arm | openssh | mesa | qemu | app)...
#
# The build scripts run it for themselves, and `make` for all of them before it builds anything.
set -eu

missing=
packages=
need() { # package what command...
    package=$1 what=$2
    shift 2
    case " $packages " in *" $package "*) return ;; esac
    "$@" >/dev/null 2>&1 && return
    missing="$missing
  $what ($package)"
    packages="$packages $package"
}
tool() { # package tool
    need "$1" "$2" command -v "$2"
}

probe=$(mktemp -d)
trap 'rm -rf "$probe"' EXIT INT TERM
# Whether a program that includes <header> compiles and links.
links() { # header compiler option...
    printf '#include <%s>\nint main(void) { return 0; }\n' "$1" >"$probe/probe.c"
    compiler=$2
    shift 2
    "$compiler" -o "$probe/probe" "$probe/probe.c" "$@"
}
links_glib() {
    flags=$(pkg-config --static --cflags --libs glib-2.0) && links glib.h gcc -fPIE -static-pie $flags
}

# What unpacking, building and checking any of the guest's Linux parts takes.
common() {
    tool gcc gcc
    tool binutils readelf
    tool tar tar
    tool xz xz
    tool gzip gzip
    tool diffutils cmp
    tool findutils find
    tool gawk awk
}

for build do
    case $build in
        kernel)
            common
            tool make make
            tool flex flex
            tool bison bison
            tool bc bc
            tool perl-interpreter perl
            tool git git
            tool kmod depmod
            tool rsync rsync
            need elfutils-libelf-devel "libelf's headers" links gelf.h gcc -lelf
            ;;
        qemu-arm)
            common
            # QEMU's release has its own Meson.
            tool python3 python3
            tool ninja-build ninja
            tool pkgconf-pkg-config pkg-config
            tool git git
            need glibc-static "the static C library" links stdio.h gcc -fPIE -static-pie
            # glib2-static needs the static libraries of the two others.
            need "glib2-static pcre2-static zlib-ng-compat-static" "the static GLib" links_glib
            ;;
        openssh)
            common
            tool make make
            tool musl-gcc musl-gcc
            need musl-libc-static "the static musl" links stdio.h musl-gcc -static
            ;;
        mesa)
            common
            tool gcc-c++ g++
            tool git git
            tool meson meson
            tool ninja-build ninja
            tool pkgconf-pkg-config pkg-config
            need python3-mako "Python's Mako" python3 -c 'import mako'
            need python3-pyyaml "Python's PyYAML" python3 -c 'import yaml'
            tool bison bison
            tool flex flex
            tool binutils-arm-linux-gnu "${OBJCOPY:-arm-linux-gnu-objcopy}"
            ;;
        qemu)
            # The compiler and everything else comes from the vendor folder.
            tool binutils objdump
            tool make make
            tool git git
            tool tar tar
            tool xz xz
            tool gzip gzip
            tool bzip2 bzip2
            tool zstd zstd
            tool diffutils cmp
            tool gawk awk
            ;;
        app)
            tool gcc gcc
            tool pkgconf-pkg-config pkg-config
            need alsa-lib-devel "ALSA's headers" pkg-config --exists alsa
            ;;
        *)
            echo "check-tools.sh: unknown build $build" >&2
            exit 2
            ;;
    esac
done

[ -n "$missing" ] || exit 0
{
    echo "Missing in $(sed -n 's/^PRETTY_NAME="\(.*\)"$/\1/p' /etc/os-release 2>/dev/null || uname) (in brackets, Fedora's packages):$missing"
    if command -v dnf >/dev/null; then
        echo "Install them with: sudo dnf install$packages"
    else
        echo "Install this system's packages for them."
    fi
} >&2
exit 1
