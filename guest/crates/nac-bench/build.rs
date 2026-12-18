//! Links the prebuilt EEMBC CoreMark static archive (`libcoremark.a`) when `NAC_BENCH_COREMARK_DIR`
//! is set (as `make bench` does).
//!
//! `rerun-if-env-changed=NAC_BENCH_COREMARK_DIR` is always emitted; `rerun-if-changed` is emitted
//! only when the archive actually exists, so `make guest` and `make check` never mark the crate
//! dirty or warn when CoreMark has not been built, while `make bench` still relinks after a
//! `libcoremark.a` rebuild.

use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(have_coremark)");
    println!("cargo:rerun-if-env-changed=NAC_BENCH_COREMARK_DIR");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if target_os != "linux" || target_arch != "arm" {
        return;
    }

    let Some(dir) = env::var_os("NAC_BENCH_COREMARK_DIR").map(PathBuf::from) else {
        return;
    };
    let archive = dir.join("libcoremark.a");
    if archive.is_file() {
        println!("cargo:rerun-if-changed={}", archive.display());
        println!("cargo:rustc-cfg=have_coremark");
        println!("cargo:rustc-link-search=native={}", dir.display());
        println!("cargo:rustc-link-lib=static=coremark");
    }
}
