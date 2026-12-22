"""Writes the licence texts and copyright notices of what is in the nactwin program itself.

    app-licenses.py <target>    e.g. x86_64-pc-windows-gnu

The program's Rust crates come from cargo, their texts from the crates. A crate without one gets the
standard text of its licence; a crate with a font, or with a licence, that isn't known here is an
error. What the program embeds, the emulator's runtime, has its texts in the runtime folder.

Runs in the repository, on the system the program is built on; for macOS after `make qemu`. It isn't
part of licenses.py because a change to that one has every prebuilt part built again.
"""

import json
import re
import shutil
import sys
from html import unescape
from pathlib import Path

from licenses import LICENCE_FILE, release_files, run, section

RUST_DOCS = Path(run("rustc", "--print", "sysroot").strip()) / "share/doc/rust"
FONTS = Path("crates/nactwin/assets/fonts")
# Folders of a crate that aren't in the program.
UNUSED = {"tests", "examples", "benches", "assets"}


def crates(target):
    """The crates linked into the program, as cargo's metadata describes them."""
    tree = run("cargo", "tree", "--locked", "-p", "nactwin", "--target", target, "--edges", "normal",
               "--prefix", "none", "--format", "{p}")
    used = {tuple(line.split()[:2]) for line in tree.splitlines() if line}
    data = json.loads(run("cargo", "metadata", "--locked", "--format-version=1", "--filter-platform", target))
    packages = [p for p in data["packages"] if (p["name"], "v" + p["version"]) in used]
    if len(packages) != len(used):
        raise SystemExit("app-licenses.py: cargo tree and cargo metadata disagree")
    return sorted(packages, key=lambda p: (p["name"], p["version"]))


def files_of(folder, wanted):
    return sorted(f for f in folder.rglob("*")
                  if f.is_file() and wanted(f) and not UNUSED & set(f.relative_to(folder).parts))


def read(file):
    return file.read_text(encoding="utf-8", errors="replace")


def standard_text(package):
    """The licence of a crate that has no text of its own."""
    offered = set(re.split(r"[\s/()]+", package["license"]))
    for licence in ("Apache-2.0", "MIT"):
        if licence in offered:
            break
    else:
        raise SystemExit(f"app-licenses.py: {package['name']} has no licence text ({package['license']})")
    text = read(RUST_DOCS / f"licenses/{licence}.txt")
    if licence == "MIT":
        holders = ", ".join(package["authors"]) or f"the authors of {package['name']}"
        text = re.sub(r"^Copyright \(c\).*$", lambda _: f"Copyright (c) {holders}", text, flags=re.MULTILINE)
        if holders not in text:
            raise SystemExit("app-licenses.py: Rust's text of the MIT licence has changed")
    return f"The crate has no licence text with it. This is the standard text of {licence}.\n\n{text}"


def fonts_of(package, folder):
    """The licences of the fonts in a crate."""
    fonts = files_of(folder, lambda f: f.suffix.lower() in (".ttf", ".otf"))
    if not fonts:
        return []
    if package["name"] == "epaint_default_fonts":
        # The crate has only a summary of Hack's licence.
        return [f"[{f.name}]\n\n{read(f)}" for f in files_of(folder, lambda f: f.suffix == ".txt")] + [
            "[NotoEmoji-Regular.ttf: OFL.txt]\n\nCopyright 2013 Google Inc. All Rights Reserved.",
            "[Ubuntu-Light.ttf: UFL.txt]\n\nCopyright 2011 Canonical Ltd.",
            f"[Hack-Regular.ttf]\n\n{read(Path('release/Hack-LICENSE.md'))}"]
    if package["name"] == "sctk-adwaita":
        text = read(FONTS / "Questrial/OFL.txt")
        return ["[Cantarell-Regular.ttf]\n\n"
                "Copyright (c) 2009-2011, Understanding Limited (dave@understandinglimited.com),\n"
                "Copyright (c) 2010-2011, Jakub Steiner (jimmac@gmail.com).\n\n"
                + text[text.index("This Font Software is licensed"):]]
    raise SystemExit(f"app-licenses.py: the licences of {package['name']}'s fonts aren't known")


def main(target):
    section("nactwin", read(Path("LICENSE")))
    section("The instrument cluster's font Science Gothic", read(FONTS / "ScienceGothic/OFL.txt"))
    section("The instrument cluster's font Questrial", read(FONTS / "Questrial/OFL.txt"))
    section("The Hamburg loop",
            "Contains information from OpenStreetMap, (c) OpenStreetMap contributors\n"
            "(https://www.openstreetmap.org/copyright), which is made available under the Open Database\n"
            "License 1.0: https://opendatacommons.org/licenses/odbl/1-0/")
    section("The catalogue of FM transmitters",
            "Adapted from German Wikipedia, CC BY-SA 4.0. The authors and the licence are in the folder\n"
            "transmitters/ beside this file.")
    for package in crates(target):
        if package["source"] is None:
            continue
        folder = Path(package["manifest_path"]).parent
        texts = [read(f) for f in files_of(folder, lambda f: LICENCE_FILE.match(f.name) and f.suffix != ".rs")]
        name, version = package["name"], package["version"]
        section(f"{name} {version} ({package['license']})",
                f"Source: https://static.crates.io/crates/{name}/{name}-{version}.crate",
                *(texts or [standard_text(package)]), *fonts_of(package, folder))
    text = re.sub(r"<[^>]+>", "", read(RUST_DOCS / "COPYRIGHT-library.html"))
    section("Rust's standard library", re.sub(r"\n\s*\n+", "\n\n", unescape(text)))
    if target.endswith("-windows-gnu"):
        # MSYS2's GCC has them with it, as Rust links its C runtime.
        licences = Path(shutil.which("gcc")).parent.parent / "share/licenses"
        section("mingw-w64's C runtime", read(licences / "crt/COPYING.MinGW-w64-runtime.txt"))
        section("mingw-w64's winpthreads", read(licences / "libwinpthread/COPYING"))
    if target.endswith("-apple-darwin"):
        # The other systems' QEMU is a prebuilt part, which has these with it.
        qemu, *ipxe = release_files("qemu.tar.xz", "LICENSE", "roms/ipxe/COPYING", "roms/ipxe/COPYING.GPLv2")
        section("QEMU (its libraries: qemu/licenses/)", qemu)
        section("iPXE: QEMU's efi-virtio.rom", *ipxe)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8", newline="\n")
    main(*sys.argv[1:])
