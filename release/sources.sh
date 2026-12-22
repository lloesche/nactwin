#!/bin/sh
# Collects the complete sources of a guest-linux or qemu part (see parts.sh), which the GPL and LGPL
# ask to be offered beside it.
#
#   sources.sh <part> <vendor dir> <output dir>
#
# <part>-<key>-sources.tar has the releases of the vendor folder, our patches and build scripts, and
# for a guest-linux part Ubuntu's source packages, in the versions used, of the libraries linked
# into qemu-arm. GCC's own library isn't among them: its licence has an exception for programs GCC
# compiled.
#
# Runs on Ubuntu, where the part was built; apt needs source repositories.
set -eu
export LC_ALL=C

[ $# -eq 3 ] || { echo "usage: sources.sh <part> <vendor dir> <output dir>" >&2; exit 2; }
HERE=$(cd "$(dirname "$0")" && pwd)
PART=$1 VENDOR=$2 OUT=$3
staging=$(mktemp -d)
trap 'rm -rf "$staging"' EXIT
FOLDER=$staging/$PART-sources
mkdir -p "$FOLDER/vendor" "$OUT"

list=$(sh "$HERE/parts.sh" inputs "$PART")
printf '%s\n' "$list" | sed -n 's,^[^ ]* vendor/,,p' | while read -r archive; do
    cp "$VENDOR/$archive" "$FOLDER/vendor/"
done
printf '%s\n' "$list" | sed -n '/ vendor\//d; s/^[0-9a-f]\{40\} //p' >"$staging/files"
(cd "$HERE/.." && printf '%s\n' Makefile LICENSE crates/nac-fetch/manifest.json emu/check-tools.sh |
    cat - "$staging/files" | tar -T - -cf -) | tar -C "$FOLDER" -xf -

ubuntu_sources() {
    mkdir "$FOLDER/ubuntu"
    python3 "$HERE/licenses.py" --packages "$PART" | sort -u >"$staging/packages"
    [ -s "$staging/packages" ] || { echo "sources.sh: no linked packages found" >&2; exit 1; }
    while read -r package; do
        # shellcheck disable=SC2016 # dpkg's own variables
        dpkg-query -W -f '${source:Package}=${source:Version}\n' "$package"
    done <"$staging/packages" | grep -v '^gcc-' | sort -u | tee "$FOLDER/ubuntu/VERSIONS" |
        while read -r source; do
            (cd "$FOLDER/ubuntu" && apt-get source --download-only "$source" </dev/null)
        done
    [ "$(find "$FOLDER/ubuntu" -name '*.dsc' | wc -l)" -eq "$(wc -l <"$FOLDER/ubuntu/VERSIONS")" ] || {
        echo "sources.sh: not every source package was found" >&2
        exit 1
    }
}
case $PART in guest-linux-*) ubuntu_sources ;; esac
tar --sort=name --owner=0 --group=0 --numeric-owner -C "$staging" \
    -cf "$OUT/$PART-$(sh "$HERE/parts.sh" key "$PART")-sources.tar" "$PART-sources"
(cd "$FOLDER" && find . -maxdepth 2 | sort)
