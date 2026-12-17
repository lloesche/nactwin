//! Names the library the way the firmware's programs ask for it, and makes Mesa's EGL one of
//! its dependencies, found in the guest's /usr/lib/soft-gpu.
//!
//! Mesa has to be loaded with the process, not by `dlopen` on first use: its libraries use
//! thread-local storage (some of it in the initial-exec model, which marks them STATIC_TLS),
//! and EGLIBC 2.11 hands a NULL thread-local address to the static initialisers of such a
//! library loaded later. As a dependency of libEGL.so.1, which the firmware's programs link,
//! Mesa is loaded and set up with them.
//!
//! Mesa is built by mesa/build.sh into data/soft-gpu/payload ($SOFT_GPU_MESA_DIR names another
//! place). Without it the library is built without the dependency (and isn't installed: the
//! Makefile installs it only together with Mesa).

use std::env;
use std::path::PathBuf;

/// Where Mesa lives in the guest; also the library's run-time search path.
const GUEST_DIR: &str = "/usr/lib/soft-gpu";
const MESA_EGL: &str = "libEGL_mesa.so.1";

fn main() {
    println!("cargo:rustc-env=SOFT_GPU_DIR={GUEST_DIR}");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    println!("cargo:rustc-cdylib-link-arg=-soname=libEGL.so.1");

    println!("cargo:rerun-if-env-changed=SOFT_GPU_MESA_DIR");
    let mesa = env::var_os("SOFT_GPU_MESA_DIR").map(PathBuf::from).unwrap_or_else(|| {
        let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("set by cargo"));
        manifest.join("../../../data/soft-gpu/payload/usr/lib/soft-gpu")
    });
    let library = mesa.join(MESA_EGL);
    println!("cargo:rerun-if-changed={}", library.display());
    if library.is_file() {
        println!("cargo:rustc-link-search=native={}", mesa.display());
        println!("cargo:rustc-cdylib-link-arg=--no-as-needed");
        println!("cargo:rustc-cdylib-link-arg=-l:{MESA_EGL}");
        println!("cargo:rustc-cdylib-link-arg=-rpath={GUEST_DIR}");
    } else {
        println!(
            "cargo:warning=no Mesa at {}: libEGL.so.1 is built without it (see mesa/build.sh)",
            mesa.display()
        );
    }
}
