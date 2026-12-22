//! winston, the program that loads the plugin, has the `wlxs_*` functions it calls: here alone,
//! the linker accepts symbols that no library has (`guest/check-imports.sh` checks them).

fn main() {
    println!("cargo::rustc-cdylib-link-arg=-zundefs");
}
