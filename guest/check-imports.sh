#!/bin/sh
# Checks the output plugin's imports, and the symbol lists the guest libraries are linked with
# (crates/firmware-stubs/symbols).
#
#   check-imports.sh <output plugin> [<dir of firmware libraries>]
#
# The linker reports symbols that no library has, but not for the plugin, which calls functions of
# the program that loads it: those are checked here. Given the firmware's own libraries, named as
# in symbols/, the lists are compared with them as well.
#
# Needs readelf ($READELF).
set -eu
export LC_ALL=C

[ $# -ge 1 ] && [ $# -le 2 ] || {
    echo "usage: check-imports.sh <output plugin> [<dir of firmware libraries>]" >&2
    exit 2
}
SYMBOLS=$(cd "$(dirname "$0")" && pwd)/crates/firmware-stubs/symbols
failed=

# The dynamic symbols of a library that are undefined (UND) or defined (DEF): name[ version].
symbols() { # UND|DEF library
    "${READELF:-readelf}" -W --dyn-syms "$2" | awk -v want="$1" '
        $1 ~ /^[0-9]+:$/ && $8 != "" && ($7 == "UND" ? "UND" : "DEF") == want {
            sub(/@+/, " ", $8)
            print $8
        }' | sort -u
}

imports=$(symbols UND "$1")
[ -n "$imports" ] || { echo "check-imports.sh: no imports in $1" >&2; exit 1; }
# Besides what the lists have: winston's functions, and what the compiler refers to for unwinding
# and never calls.
unknown=$(echo "$imports" | grep -vxF "$(cat "$SYMBOLS"/*)" |
    grep -vE '^(wlxs_.*|__aeabi_unwind_cpp_pr[01]|rust_eh_personality)$' || true)
[ -z "$unknown" ] || {
    failed=1
    printf 'check-imports.sh: %s uses what no list in symbols/ has:\n%s\n' "$1" "$unknown" >&2
}

if [ $# -eq 2 ]; then
    for list in "$SYMBOLS"/*; do
        soname=$(basename "$list")
        absent=$(grep -vxF "$(symbols DEF "$2/$soname")" "$list" || true)
        [ -z "$absent" ] || {
            failed=1
            printf 'check-imports.sh: the firmware'"'"'s %s lacks:\n%s\n' "$soname" "$absent" >&2
        }
    done
fi
[ -z "$failed" ]
