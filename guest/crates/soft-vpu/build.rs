//! Names the shared library `libvpu.so.4` and, when the opt-in `openh264` feature is enabled,
//! links the prebuilt `libopenh264dec.a` archive produced by `openh264/build.sh`.

use std::env;
use std::path::PathBuf;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-cdylib-link-arg=-soname=libvpu.so.4");
    }

    if env::var_os("CARGO_FEATURE_OPENH264").is_none() {
        return;
    }

    println!("cargo:rerun-if-env-changed=SOFT_VPU_OPENH264_DIR");
    let dir = env::var_os("SOFT_VPU_OPENH264_DIR").map(PathBuf::from).unwrap_or_else(|| {
        let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("set by cargo"));
        manifest.join("../../../data/soft-vpu")
    });
    let archive = dir.join("libopenh264dec.a");
    println!("cargo:rerun-if-changed={}", archive.display());
    assert!(
        archive.is_file(),
        "soft-vpu feature `openh264` requires {} (run `make soft-vpu` or openh264/build.sh)",
        archive.display()
    );
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rustc-link-lib=static=openh264dec");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-lib=dylib=pthread");
        println!("cargo:rustc-link-lib=dylib=m");
    }
}
