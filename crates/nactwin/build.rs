//! Embeds the emulator's runtime folder into the executable when `NACTWIN_EMBED_RUNTIME` names
//! one (`make dist` does), so a single file carries QEMU, the guest kernel and the guest
//! components. The folder is packed as a gzip-compressed tar archive; the program unpacks it on
//! first use (see `src/machine/embedded.rs`). Without the variable nothing is embedded and the
//! program looks for a runtime folder instead.

use std::env;
use std::fs::File;
use std::hash::{DefaultHasher, Hasher};
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::write::GzEncoder;

const RUNTIME_ENV: &str = "NACTWIN_EMBED_RUNTIME";

fn main() -> io::Result<()> {
    println!("cargo::rerun-if-env-changed={RUNTIME_ENV}");
    println!("cargo::rustc-check-cfg=cfg(embedded_runtime)");
    let Some(dir) = env::var_os(RUNTIME_ENV).filter(|dir| !dir.is_empty()) else {
        return Ok(());
    };
    let dir = PathBuf::from(dir);
    for file in ["kernel", "nac-init", "qemu-arm"] {
        if !dir.join(file).is_file() {
            panic!("{RUNTIME_ENV}={}: the runtime folder has no {file}", dir.display());
        }
    }
    let qemu_dir = dir.join("qemu");
    if qemu_dir.exists() {
        let target = |key: &str| env::var(format!("CARGO_CFG_TARGET_{key}")).expect("set by cargo");
        let exe_suffix = if target("OS") == "windows" { ".exe" } else { "" };
        let arch = target("ARCH");
        // `nac_emu::QEMU_PROGRAM`: QEMU names its programs by architecture, as Rust does.
        let program = format!("qemu-system-{arch}{exe_suffix}");
        // The arm64 board starts the kernel without any boot ROM.
        let boot_roms: &[&str] = if arch == "x86_64" {
            &["share/bios-256k.bin", "share/linuxboot_dma.bin"]
        } else {
            &[]
        };
        for file in [program.as_str()].iter().chain(boot_roms) {
            if !qemu_dir.join(file).is_file() {
                panic!("{RUNTIME_ENV}={}: bundled qemu/ has no {file}", dir.display());
            }
        }
    }
    watch(&dir)?;

    let archive = PathBuf::from(env::var_os("OUT_DIR").expect("set by cargo")).join("runtime.tgz");
    let encoder = GzEncoder::new(BufWriter::new(File::create(&archive)?), Compression::default());
    let mut builder = tar::Builder::new(encoder);
    builder.mode(tar::HeaderMode::Deterministic);
    builder.follow_symlinks(true);
    builder.append_dir_all(".", &dir)?;
    builder.into_inner()?.finish()?.into_inner().map_err(io::IntoInnerError::into_error)?;

    // Names the unpacked copy, so a program with a different runtime never reuses an old one.
    let mut hasher = DefaultHasher::new();
    hasher.write(&std::fs::read(&archive)?);
    println!("cargo::rustc-env=NACTWIN_RUNTIME_ID={:016x}", hasher.finish());
    println!("cargo::rustc-cfg=embedded_runtime");
    Ok(())
}

/// Rebuilds when anything in the runtime folder changes.
fn watch(dir: &Path) -> io::Result<()> {
    println!("cargo::rerun-if-changed={}", dir.display());
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            watch(&path)?;
        } else {
            println!("cargo::rerun-if-changed={}", path.display());
        }
    }
    Ok(())
}
