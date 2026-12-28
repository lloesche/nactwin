//! Embeds the program for the unit into this one when `NAC_CODING_AGENT` names it, as `make` does.
//! Without the variable nothing is embedded, and the program says so when it needs its agent.

use std::path::PathBuf;
use std::{env, fs};

const AGENT_ENV: &str = "NAC_CODING_AGENT";

fn main() {
    println!("cargo::rerun-if-env-changed={AGENT_ENV}");
    println!("cargo::rustc-check-cfg=cfg(embedded_agent)");
    let Some(path) = env::var_os(AGENT_ENV).filter(|path| !path.is_empty()) else { return };
    let path = PathBuf::from(path);
    println!("cargo::rerun-if-changed={}", path.display());
    let agent =
        fs::read(&path).unwrap_or_else(|err| panic!("{AGENT_ENV}={}: {err}", path.display()));
    let is_32_bit_arm = agent.starts_with(b"\x7fELF\x01") && agent.get(18..20) == Some(&[40, 0]);
    assert!(is_32_bit_arm, "{AGENT_ENV}={}: not a program for the unit", path.display());

    let out = PathBuf::from(env::var_os("OUT_DIR").expect("set by cargo"));
    fs::write(out.join("agent"), agent).expect("OUT_DIR is writable");
    println!("cargo::rustc-cfg=embedded_agent");
}
