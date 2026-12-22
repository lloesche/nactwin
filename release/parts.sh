#!/bin/sh
# The prebuilt parts: what the slow builds make, published once for each state of their inputs.
#
#   parts.sh inputs <part>                 lists the inputs with their checksums
#   parts.sh key <part>                    their hash, which names the published archive
#   parts.sh fetch <vendor dir> <part>...  puts the parts that belong to this checkout into
#                                          <vendor dir>/<part>/, with nac-fetch, and prints them
#
# An archive has the list of its inputs with it (INPUTS), so a part is only used for the sources it
# was built from, whether they are committed or not. fetch says why it can't have a part, leaves it
# out and ends with status 3: what happens then is up to the caller. GUEST_OUTDATED=yes uses an
# older one.
#
# .github/workflows/parts.yml builds and publishes them.
set -eu
export LC_ALL=C

# Raise it by hand when the parts have to be built again although none of their inputs changed: the
# inputs leave out the Makefile, emu/check-tools.sh, and the workflow with the tools it installs.
RECIPE=1

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(dirname "$HERE")

fail() {
    echo "parts.sh: $*" >&2
    exit 1
}
sha256() {
    if command -v sha256sum >/dev/null; then sha256sum; else shasum -a 256; fi | cut -d ' ' -f 1
}

# What each part is built from: files and folders of the repository, and groups of nac-fetch's
# manifest. How it is packed counts too.
inputs() { # part
    rust=
    case $1 in
        guest-linux-x86_64 | guest-linux-aarch64)
            paths="emu/guest-arch.sh emu/kernel emu/openssh emu/qemu-arm"
            groups="kernel qemu-arm openssh"
            ;;
        guest-code)
            # licenses.py checks that the crates are all the guest's code depends on.
            paths="Cargo.toml guest crates/nac-csr crates/nac-cuse crates/nac-dirana crates/nac-gnss
                crates/nac-gpio crates/nac-i2c crates/nac-iio crates/nac-image crates/nac-link
                crates/nac-lvds crates/nac-mfi crates/nac-vuc"
            groups="mesa"
            rust=$(cat "$ROOT/rust-version")
            ;;
        qemu-windows-x86_64 | qemu-linux-x86_64)
            paths="emu/qemu"
            groups="qemu qemu-arm mesa" # the Makefile's QEMU_GROUPS
            ;;
        *) fail "unknown part $1" ;;
    esac
    cd "$ROOT"
    command -v git >/dev/null || fail "git is missing, which finds the prebuilt parts for these" \
        "sources. Install it, or build everything: make PREBUILT=no"
    git rev-parse --git-dir >/dev/null || fail "$ROOT is no git checkout, so the prebuilt parts for" \
        "it can't be found. Clone the repository, or build everything: make PREBUILT=no"
    echo "part $1"
    echo "recipe $RECIPE"
    [ -z "$rust" ] || echo "rust $rust"
    # shellcheck disable=SC2086 # lists of names without spaces
    files=$(git ls-files -co --exclude-standard -- $paths "release/contents/$1.txt" \
        release/licenses.py release/pack.sh ':!*/tests/*' ':!guest/crates/nac-bench/*' |
        sort -u | while read -r file; do [ ! -f "$file" ] || printf '%s\n' "$file"; done)
    # Git's own checksums: the same whatever line endings the checkout has.
    printf '%s\n' "$files" | git hash-object --stdin-paths | {
        while read -r hash; do
            printf '%s %s\n' "$hash" "${files%%
*}"
            files=${files#*
}
        done
    }
    # The parts are built on Linux; the groups of the one for arm64 are the same for every host.
    awk -F '"' -v groups="$groups" '
        BEGIN { count = split(groups, names, " "); for (i in names) wanted[names[i]] = 1 }
        $2 == "name" { here = 1 }
        $2 == "sha256" { sum = $4 }
        $2 == "group" { group = $4 }
        $2 == "hosts" { here = /"linux-x86_64"/ }
        $2 == "path" && here && group in wanted {
            print sum, "vendor/" $4
            if (!found[group]++) count--
        }
        END { exit count != 0 }' crates/nac-fetch/manifest.json ||
        fail "the manifest lacks one of the groups $groups"
}

key() { # part
    list=$(inputs "$1")
    printf '%s\n' "$list" | sha256 | cut -c 1-16
}

fetch() { # vendor-dir part...
    vendor=$1
    shift
    result=0
    for part do
        list=$(inputs "$part")
        have=$vendor/$part/INPUTS
        if [ "$list" = "$(cat "$have" 2>/dev/null)" ]; then
            echo "parts.sh: $vendor/$part belongs to these sources" >&2
            printf "%s " "$part"
            continue
        fi
        if [ "${GUEST_OUTDATED:-}" = yes ] && [ -f "$have" ]; then
            echo "parts.sh: using $vendor/$part, which was built from OTHER sources" >&2
            printf "%s " "$part"
            continue
        fi
        key=$(printf '%s\n' "$list" | sha256 | cut -c 1-16)
        status=0
        "${CARGO:-cargo}" run --release -q --manifest-path "$ROOT/Cargo.toml" -p nac-fetch -- \
            "$vendor" --part "$part" "$key" >&2 || status=$?
        if [ "$status" -eq 0 ]; then
            printf "%s " "$part"
            continue
        fi
        result=3
        {
            # 3: not published. Otherwise nac-fetch has said what went wrong.
            if [ "$status" -eq 3 ]; then
                echo "parts.sh: $part has not been published for the sources in this checkout"
            else
                echo "parts.sh: $part could not be fetched"
            fi
            if [ -f "$have" ]; then
                echo "These differ from the one in $vendor/$part:"
                # Each list has a line once, so what is there twice is the same in both.
                printf '%s\n' "$list" | sort - "$have" | uniq -u |
                    sed 's/^[0-9a-f]\{40,\} //; s/^/    /' | sort -u | head -n 20
            fi
        } >&2
    done
    return "$result"
}

usage() {
    echo "usage: parts.sh inputs|key <part> | fetch <vendor dir> <part>..." >&2
    exit 2
}
# Called plainly, not in a condition: there the shell would go on after an error.
case ${1:-} in
    inputs | key) [ $# -eq 2 ] || usage ;;
    fetch) [ $# -ge 2 ] || usage ;;
    *) usage ;;
esac
"$@"
