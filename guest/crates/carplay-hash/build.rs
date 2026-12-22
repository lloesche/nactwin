//! The patched firmware library calls into this one for as long as the process lives, so this one
//! must never be unloaded.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var("TARGET").as_deref() == Ok("armv7-unknown-linux-gnueabi") {
        println!("cargo::rustc-cdylib-link-arg=-znodelete");
    }
}
