//! Makes the libraries `symbols/` lists (see `src/lib.rs`): an assembly file with the symbols,
//! assembled by `rustc` and linked by the `rust-lld` that comes with it, so that nothing else is
//! needed.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo::rerun-if-changed=symbols");
    let target = variable("TARGET").into_string().expect("target triples are ASCII");
    if target != "armv7-unknown-linux-gnueabi" {
        // The host's tests of the guest libraries don't link the firmware's.
        return;
    }
    let out = PathBuf::from(variable("OUT_DIR"));
    let linker = rust_lld();
    for entry in fs::read_dir("symbols").expect("symbols/ is next to this script") {
        let path = entry.expect("symbols/ is readable").path();
        let soname = path.file_name().and_then(|name| name.to_str()).expect("sonames are ASCII");
        let list = fs::read_to_string(&path).expect("symbol lists are text");
        make_library(soname, &list, &target, &linker, &out);
    }
    println!("cargo::rustc-link-search=native={}", out.display());
}

fn make_library(soname: &str, list: &str, target: &str, linker: &Path, out: &Path) {
    let mut assembly = String::new();
    let mut versions = BTreeMap::<&str, String>::new();
    for line in list.lines() {
        let (symbol, version) = line.split_once(' ').map_or((line, None), |(s, v)| (s, Some(v)));
        writeln!(assembly, ".globl {symbol}\n.type {symbol}, %function\n{symbol}:")
            .expect("writing to a string");
        if let Some(version) = version {
            *versions.entry(version).or_default() += &format!("{symbol}; ");
        }
    }

    let object = out.join(format!("{soname}.o"));
    let source = object.with_extension("rs");
    let code = format!("#![no_std]\ncore::arch::global_asm!(r#\"{assembly}\"#);\n");
    fs::write(&source, code).expect("OUT_DIR is writable");
    run(Command::new(variable("RUSTC"))
        .args(["--crate-type=lib", "--crate-name=stubs", "--emit=obj", "--target", target])
        .arg("-o")
        .arg(&object)
        .arg(&source));

    // `-l<name>` looks for lib<name>.so.
    let name = soname.split_inclusive(".so").next().expect("a soname has .so");
    let mut link = Command::new(linker);
    link.args(["-flavor", "gnu", "-shared", "-soname", soname, "-o"]).arg(out.join(name));
    if !versions.is_empty() {
        let script = object.with_extension("map");
        let nodes: String = versions
            .iter()
            .map(|(version, symbols)| format!("{version} {{ {symbols}}};\n"))
            .collect();
        fs::write(&script, nodes).expect("OUT_DIR is writable");
        link.arg("--version-script").arg(script);
    }
    run(link.arg(&object));
}

/// The linker in the toolchain of the `rustc` that builds this.
fn rust_lld() -> PathBuf {
    let rustc =
        Command::new(variable("RUSTC")).args(["--print", "sysroot"]).output().expect("rustc runs");
    let sysroot = String::from_utf8(rustc.stdout).expect("the toolchain's path is UTF-8");
    let mut path = PathBuf::from(sysroot.trim_end());
    path.extend(["lib", "rustlib"]);
    path.push(variable("HOST"));
    path.extend(["bin", "rust-lld"]);
    path.with_extension(env::consts::EXE_EXTENSION)
}

fn run(command: &mut Command) {
    let status = command.status().unwrap_or_else(|error| panic!("{command:?}: {error}"));
    assert!(status.success(), "{command:?}: {status}");
}

fn variable(name: &str) -> OsString {
    env::var_os(name).unwrap_or_else(|| panic!("cargo sets {name} for build scripts"))
}
