//! Fetches the external files nactwin is built with (sources and tools) into the
//! vendor folder, as `manifest.json` pins them. What is there already is left alone, so a run
//! with nothing missing needs no network.
//!
//! ```text
//! nac-fetch <vendor dir> [<group>...]
//! nac-fetch <vendor dir> --part <name> <key>
//! ```
//!
//! Groups are named for the make targets that need them; without any, every group is fetched.
//! `--part` fetches one of our own prebuilt parts instead (`release/parts.sh`, which knows the key
//! for the checkout) and ends with status 3 if nothing is published under that key.
//! The vehicle's firmware, maps, keys and licences are never fetched: they are the user's own.

use std::{error::Error, io::Read, path::Path, process::ExitCode, time::Duration};

use ureq::tls::{RootCerts, TlsConfig};

use manifest::Entry;
use vendor::Vendor;

mod manifest;
mod unpack;
mod vendor;

const USAGE: &str = "usage: nac-fetch <vendor dir> [<group>... | --part <name> <key>]";

/// Where the prebuilt parts are published: `<name>-<key>.tar.xz` and, beside it, its checksum.
const PARTS: &str = "https://github.com/lloesche/nactwin/releases/download/parts";

/// The exit status for a part that isn't published.
const NOT_PUBLISHED: u8 = 3;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((dir, groups)) = args.split_first().filter(|(dir, _)| !dir.starts_with('-')) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let dir = Path::new(dir);
    let result = match groups {
        [option, name, key] if option == "--part" => fetch_part(dir, name, key),
        _ => run(dir, groups).map(|()| true),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(NOT_PUBLISHED),
        Err(error) => {
            eprintln!("nac-fetch: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(dir: &Path, groups: &[String]) -> Result<(), Box<dyn Error>> {
    let entries = manifest::load()?;
    let wanted = manifest::select(&entries, groups, &manifest::host())?;
    let vendor = open_vendor(dir)?;
    let agent = agent();
    let open = |url: &str| open(&agent, url);
    for entry in wanted {
        let Entry { name, version, licence, url, path, .. } = entry;
        let place = dir.join(path);
        let place = place.display();
        if vendor.has(entry).map_err(|error| format!("{place}: {error}"))? {
            println!("nac-fetch: {place} is there ({name} {version})");
            continue;
        }
        println!("nac-fetch: fetching {name} {version} ({licence}) from {url}");
        vendor.fetch(entry, &open).map_err(|error| format!("{name} {version}: {error}"))?;
        println!("nac-fetch: {place} is ready");
    }
    Ok(())
}

/// Fetches a prebuilt part into its folder, replacing the one there. False if it isn't published.
fn fetch_part(dir: &Path, name: &str, key: &str) -> Result<bool, Box<dyn Error>> {
    let url = format!("{PARTS}/{name}-{key}.tar.xz");
    let agent = agent();
    let sum = match agent.get(format!("{url}.sha256")).call() {
        Ok(response) => response.into_body().read_to_string()?,
        Err(ureq::Error::StatusCode(404)) => return Ok(false),
        Err(error) => return Err(format!("{url}.sha256: {error}").into()),
    };
    let entry = Entry {
        name: name.to_owned(),
        version: key.to_owned(),
        licence: "its LICENSES.txt".to_owned(),
        sha256: sum.split_whitespace().next().unwrap_or_default().to_owned(),
        group: String::new(),
        hosts: None,
        path: format!("{name}.tar.xz"),
        url,
        mirrors: Vec::new(),
    };
    println!("nac-fetch: fetching {}", entry.url);
    let vendor = open_vendor(dir)?;
    vendor
        .fetch(&entry, &|url| open(&agent, url))
        .and_then(|()| vendor.unpack(&entry.path, name))
        .map_err(|error| format!("{name}: {error}"))?;
    println!("nac-fetch: {} is ready", dir.join(name).display());
    Ok(true)
}

fn open_vendor(dir: &Path) -> Result<Vendor, String> {
    Vendor::open(dir).map_err(|error| format!("{}: {error}", dir.display()))
}

fn open(agent: &ureq::Agent, url: &str) -> Result<Box<dyn Read>, Box<dyn Error>> {
    Ok(Box::new(agent.get(url).call()?.into_body().into_reader()))
}

/// HTTPS only, also after redirects, with the certificates the system trusts: a company's proxy
/// may have its own. The time for a whole file is generous (QEMU's source is
/// 180 MB), but a server that stops sending can't hold up a build forever.
fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(true)
        .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
        .user_agent(concat!("nac-fetch/", env!("CARGO_PKG_VERSION")))
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .timeout_recv_body(Some(Duration::from_secs(60 * 60)))
        .build()
        .into()
}
