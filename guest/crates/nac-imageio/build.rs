//! Links the program as the firmware's own programs are: against EGLIBC's dynamic loader, and
//! with `libgcc_s`. The guest's libraries need no interpreter; an executable does, and rust-lld
//! names none by itself. The prebuilt `alloc` refers to the unwinder's `_Unwind_Resume` (in
//! formatting), which `libgcc_s` provides; with `panic = "abort"` nothing ever unwinds.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
        println!("cargo:rustc-link-arg-bins=--dynamic-linker=/lib/ld-linux.so.3");
        println!("cargo:rustc-link-lib=dylib=gcc_s");
    }
}
