"""Writes the licence texts and copyright notices of everything in a prebuilt part (see parts.sh).

    licenses.py <part>              the text, for the part's LICENSES.txt
    licenses.py --packages <part>   the Ubuntu packages with the libraries linked into it

What a part contains comes from the build itself: the libraries in qemu-arm from its linker map, the
Rust crates from cargo. The texts are those of the releases, packages and crates used. A crate
without a licence text, or a folder parts.sh doesn't count among the inputs, is an error.

Runs on Ubuntu, in the repository, after the part was built.
"""

import html
import json
import re
import subprocess
import sys
import tarfile
from pathlib import Path

VENDOR = Path("vendor")
COMMON = Path("/usr/share/common-licenses")
MUSL_TARGETS = ("x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl")
ARM_TARGET = "armv7-unknown-linux-gnueabi"
LICENCE_FILE = re.compile(r"(licen[cs]e|copying|copyright|notice|unlicense)", re.IGNORECASE)


def run(*command, **options):
    return subprocess.run(command, check=True, capture_output=True, text=True, **options).stdout


def section(title, *texts):
    print("=" * 80, title, "=" * 80, *(text.strip() + "\n" for text in texts), sep="\n")


def release_files(archive, *names):
    """The texts of files in a release in the vendor folder, named without its top folder."""
    found = dict.fromkeys(names)
    with tarfile.open(VENDOR / archive) as release:
        for member in release:
            name = member.name.partition("/")[2]
            if name in found:
                found[name] = release.extractfile(member).read().decode(errors="replace")
                if None not in found.values():
                    return list(found.values())
    raise SystemExit(f"licenses.py: {archive} lacks {[n for n, t in found.items() if t is None]}")


def linked_packages(part):
    """The packages of the static libraries the linker took something from for qemu-arm."""
    arch = part.removeprefix("guest-linux-")
    text = Path(f"data/guest-build/{arch}/qemu-arm/build/qemu-arm.map").read_text()
    archives = set(re.findall(r"^(/\S+\.a)\(", text, re.MULTILINE))
    archives = {str(Path(name).resolve()) for name in archives}
    return sorted({line.split(":")[0] for line in run("dpkg", "-S", *archives).splitlines()})


def package_licence(package):
    text = Path(f"/usr/share/doc/{package}/copyright").read_text()
    # Debian's files name the common licences instead of quoting them.
    common = sorted(set(re.findall(rf"{COMMON}/([\w.-]*\w)", text)))
    return [text, *(f"[{COMMON}/{name}]\n\n{(COMMON / name).read_text()}" for name in common)]


def linux(part):
    names = ["COPYING", "LICENSES/preferred/GPL-2.0", "LICENSES/exceptions/Linux-syscall-note"]
    section("Linux, with our patches and modules: kernel, modules/", *release_files("linux.tar.xz", *names))
    section("cryptodev-linux: cryptodev.ko", *release_files("cryptodev-linux.tar.gz", "COPYING"))
    names = ["LICENSE", "COPYING", "COPYING.LIB"]
    section("QEMU, with our patches: qemu-arm", *release_files("qemu.tar.xz", *names))
    for package in linked_packages(part):
        section(f"{package} (Ubuntu), linked into qemu-arm", *package_licence(package))
    section("OpenSSH: openssh/", *release_files("openssh.tar.gz", "LICENCE"))
    section("musl (Ubuntu's musl-dev), linked into OpenSSH", *package_licence("musl-dev"))


def qemu():
    # The texts of QEMU's libraries are in the part itself: emu/qemu/build.sh puts them there.
    section("QEMU: COPYING, COPYING.LIB, and for its libraries licenses/", *release_files("qemu.tar.xz", "LICENSE"))
    section("Zig's compiler runtime, linked into QEMU", *release_files("zig.tar.xz", "LICENSE"))


def crates(target):
    """The packages of the guest's code for a target, build and test dependencies left out."""
    data = json.loads(run("cargo", "metadata", "--locked", "--format-version=1",
                          "--filter-platform", target, cwd="guest"))
    nodes = {node["id"]: node for node in data["resolve"]["nodes"]}
    reached, todo = set(), list(data["workspace_members"])
    while todo:
        package = todo.pop()
        if package not in reached:
            reached.add(package)
            todo += [dep["pkg"] for dep in nodes[package]["deps"]
                     if any(kind["kind"] is None for kind in dep["dep_kinds"])]
    return [package for package in data["packages"] if package["id"] in reached]


def code():
    packages = {p["id"]: p for target in (*MUSL_TARGETS, ARM_TARGET) for p in crates(target)}
    inputs = run("sh", "release/parts.sh", "inputs", "guest-code")
    section("nactwin's own code", Path("LICENSE").read_text())
    for package in sorted(packages.values(), key=lambda p: (p["name"], p["version"])):
        folder = Path(package["manifest_path"]).parent
        if package["source"] is None:
            manifest = folder.relative_to(Path.cwd()) / "Cargo.toml"
            if folder.name != "nac-bench" and f" {manifest}\n" not in inputs:
                raise SystemExit(f"licenses.py: parts.sh doesn't have {manifest} among the inputs")
            continue
        files = sorted(f for f in folder.iterdir() if f.is_file() and LICENCE_FILE.match(f.name))
        if not files:
            raise SystemExit(f"licenses.py: {package['name']} has no licence text ({folder})")
        section(f"{package['name']} {package['version']} ({package['license']})",
                *(f.read_text(errors="replace") for f in files))
    library = Path(run("rustc", "--print", "sysroot").strip()) / "share/doc/rust"
    text = re.sub(r"<[^>]+>", "", (library / "COPYRIGHT-library.html").read_text())
    section("Rust's standard library", re.sub(r"\n\s*\n+", "\n\n", html.unescape(text)))
    runtime = ["LICENSE", "lib/libcxx/LICENSE.TXT", "lib/libcxxabi/LICENSE.TXT", "lib/libunwind/LICENSE.TXT",
               "lib/libc/musl/COPYRIGHT"]
    zig, libcxx, libcxxabi, libunwind, musl = release_files("zig.tar.xz", *runtime)
    section("musl, linked into the programs by Rust", musl)
    section("Mesa: armv7/soft-gpu/", *release_files("mesa.tar.xz", "docs/license.rst"))
    # libdrm's release has its licence only at the top of each file.
    sources = release_files("libdrm.tar.xz", "xf86drm.c", "xf86drmMode.c")
    section("libdrm, linked into Mesa", *(source.partition("\n#include")[0] for source in sources))
    section("Zig's compiler runtime, linked into Mesa", zig)
    section("LLVM's libc++, libc++abi and libunwind, linked into Mesa", libcxx, libcxxabi, libunwind)


if __name__ == "__main__":
    if sys.argv[1:2] == ["--packages"]:
        print(*linked_packages(sys.argv[2]), sep="\n")
    elif sys.argv[1] == "guest-code":
        code()
    elif sys.argv[1].startswith("qemu-"):
        qemu()
    else:
        linux(sys.argv[1])
