#!/bin/sh
# Packs a prebuilt part (see parts.sh) for publishing.
#
#   pack.sh <part> <folder with its files> <output dir>
#
# Adds INPUTS and LICENSES.txt to the folder, removes the build's own .built, and writes
# <part>-<key>.tar.xz with its checksum. The folder must have exactly the files contents/<part>.txt
# lists: nothing unexpected gets published, in particular nothing of a vehicle's firmware.
#
# Runs on Ubuntu, where the part was built (licenses.py reads the licences of what was linked).
set -eu
export LC_ALL=C

[ $# -eq 3 ] || { echo "usage: pack.sh <part> <folder> <output dir>" >&2; exit 2; }
HERE=$(cd "$(dirname "$0")" && pwd)
PART=$1 FOLDER=$2 OUT=$3

rm -f "$FOLDER/.built"
sh "$HERE/parts.sh" inputs "$PART" >"$FOLDER/INPUTS"
python3 "$HERE/licenses.py" "$PART" >"$FOLDER/LICENSES.txt"

# %y: anything but a file (f), such as a link, doesn't match the list either.
(cd "$FOLDER" && find . ! -type d -printf '%y %P\n' | sort) |
    diff "$HERE/contents/$PART.txt" - || {
    echo "pack.sh: $FOLDER doesn't have the files release/contents/$PART.txt lists (<)" >&2
    exit 1
}

mkdir -p "$OUT"
archive=$PART-$(sh "$HERE/parts.sh" key "$PART").tar.xz
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 --transform="s,^\.,$PART," \
    -C "$FOLDER" -cJf "$OUT/$archive" .
(cd "$OUT" && sha256sum "$archive" >"$archive.sha256" && cat "$archive.sha256")
