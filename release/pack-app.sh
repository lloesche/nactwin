#!/bin/sh
# Packs the app for download, with the licence texts of all that is in it.
#
#   pack-app.sh version               prints the app's version
#   pack-app.sh sources               prints this system's archives of sources (see sources.sh)
#   pack-app.sh pack <name> <output dir>
#
# pack takes what `make release` has just built, on the system it is for, and makes
# nactwin-<name>-<system>.zip (.tar.xz for Linux) with one folder of that name. In it are the
# program, on a Mac as nactwin.app, and licenses/; there SOURCES.txt says where the sources are.
set -eu
export LC_ALL=C

HERE=$(cd "$(dirname "$0")" && pwd)
cd "$HERE/.."
PARTS_URL=https://github.com/lloesche/nactwin/releases/download/parts

fail() {
    echo "pack-app.sh: $*" >&2
    exit 1
}
# PARTS: the prebuilt parts in the app. SOURCE_PARTS: those whose sources cover the GPL and LGPL
# programs in it. QEMU for macOS is no part, but the archive of the one for Linux has its sources and
# build scripts too.
system=$(uname -sm)
[ "${OS:-}" != Windows_NT ] || system=Windows
case $system in
    Windows)
        SYSTEM=windows-x86_64 TARGET=x86_64-pc-windows-gnu
        SOURCE_PARTS="guest-linux-x86_64 qemu-windows-x86_64"
        PARTS="guest-code $SOURCE_PARTS"
        ;;
    "Linux x86_64")
        SYSTEM=linux-x86_64 TARGET=x86_64-unknown-linux-gnu
        SOURCE_PARTS="guest-linux-x86_64 qemu-linux-x86_64"
        PARTS="guest-code $SOURCE_PARTS"
        ;;
    "Darwin arm64")
        SYSTEM=macos-aarch64 TARGET=aarch64-apple-darwin
        SOURCE_PARTS="guest-linux-aarch64 qemu-linux-x86_64"
        PARTS="guest-code guest-linux-aarch64"
        ;;
    *) fail "nothing is published for $system" ;;
esac

version() {
    sed -n 's/^version = "\(.*\)"$/\1/p' crates/nactwin/Cargo.toml
}

sources() {
    for part in $SOURCE_PARTS; do
        key=$(sh release/parts.sh key "$part")
        echo "$part-$key-sources.tar"
    done
}

licences() { # folder
    build=${CARGO_TARGET_DIR:-target}/release
    # Those of the runtime in the program: a text for each prebuilt part, and what it adds itself.
    cp -R "$build/runtime/licenses" "$1"
    for part in $PARTS; do
        [ -s "$1/$part.txt" ] || fail "the runtime has no licence text for $part: was it built here?"
    done
    mkdir "$1/qemu"
    cp -R "$build"/runtime/qemu/COPYING* "$build/runtime/qemu/licenses" "$1/qemu/"
    python=python3
    command -v python3 >/dev/null || python=python
    PYTHONUTF8=1 "$python" release/app-licenses.py "$TARGET" >"$1/nactwin.txt"
    archives=$(sources)
    {
        echo "nactwin, with the patches, modules and build scripts of what is in it:"
        echo "    https://github.com/lloesche/nactwin/tree/$(git rev-parse HEAD)"
        echo
        echo "Linux, cryptodev-linux, QEMU and the libraries linked into them, among them glibc and"
        echo "GLib, under the GPL and LGPL: these archives, which are also beside this download"
        for archive in $archives; do
            echo "    $PARTS_URL/$archive"
        done
        echo
        echo "Rust crates, some of them under the MPL: the addresses in nactwin.txt"
    } >"$1/SOURCES.txt"
}

pack() { # name out
    folder=nactwin-$1-$SYSTEM
    mkdir -p "$2"
    out=$(cd "$2" && pwd)
    staging=$(mktemp -d)
    trap 'rm -rf "$staging"' EXIT
    root=$staging/$folder
    mkdir "$root"
    dist=${CARGO_TARGET_DIR:-target}/dist
    case $SYSTEM in
        macos-*)
            app=$root/nactwin.app
            mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
            sed "s/@VERSION@/$(version)/" release/macos/Info.plist >"$app/Contents/Info.plist"
            plutil -lint "$app/Contents/Info.plist"
            printf 'APPL????' >"$app/Contents/PkgInfo"
            cp "$dist/nactwin" "$app/Contents/MacOS/"
            cp crates/nactwin/assets/icon/nactwin.icns "$app/Contents/Resources/"
            licences "$app/Contents/Resources/licenses"
            # Last, as it covers everything in the bundle. Without a valid signature, macOS calls a
            # downloaded app damaged and offers no way to open it.
            codesign --force --sign - --timestamp=none "$app"
            codesign --verify --strict "$app"
            program=$app/Contents/MacOS/nactwin
            ;;
        *)
            program=$root/nactwin
            [ ! -f "$dist/nactwin.exe" ] || program=$program.exe
            cp "$dist/$(basename "$program")" "$program"
            licences "$root/licenses"
            ;;
    esac
    "$program" --help >/dev/null || fail "the program doesn't run"
    case $SYSTEM in
        linux-*) tar --owner=0 --group=0 --numeric-owner -C "$staging" -cJf "$out/$folder.tar.xz" "$folder" ;;
        *) (cd "$staging" && rm -f "$out/$folder.zip" && zip -qry "$out/$folder.zip" "$folder") ;;
    esac
    ls -l "$out"
}

case "${1:-} $#" in
    "version 1" | "sources 1" | "pack 3") "$@" ;;
    *)
        echo "usage: pack-app.sh version | sources | pack <name> <output dir>" >&2
        exit 2
        ;;
esac
