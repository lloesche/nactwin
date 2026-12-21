//! Fetches the external files nactwin is built with (sources, tools, QEMU for Windows) into the
//! vendor folder, as `manifest.json` pins them. What is there already is left alone, so a run
//! with nothing missing needs no network.
//!
//! ```text
//! nac-fetch <vendor dir> [<group>...]
//! ```
//!
//! Groups are named for the make targets that need them; without any, every group is fetched.
//! The vehicle's firmware, maps, keys and licences are never fetched: they are the user's own.

use std::{error::Error, io::Read, path::Path, process::ExitCode, time::Duration};

use ureq::tls::{RootCerts, TlsConfig};

use manifest::Entry;
use vendor::Vendor;

mod manifest;
mod unpack;
mod vendor;

const USAGE: &str = "usage: nac-fetch <vendor dir> [<group>...]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((dir, groups)) = args.split_first().filter(|(dir, _)| !dir.starts_with('-')) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match run(Path::new(dir), groups) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("nac-fetch: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(dir: &Path, groups: &[String]) -> Result<(), Box<dyn Error>> {
    let entries = manifest::load()?;
    let wanted = manifest::select(&entries, groups, &manifest::host())?;
    let vendor = Vendor::open(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let agent = agent();
    let open = |url: &str| -> Result<Box<dyn Read>, Box<dyn Error>> {
        Ok(Box::new(agent.get(url).call()?.into_body().into_reader()))
    };
    for entry in wanted {
        let Entry { name, version, licence, url, path, .. } = entry;
        let place = dir.join(path);
        let place = place.display();
        if vendor.has(entry).map_err(|error| format!("{place}: {error}"))? {
            println!("nac-fetch: {place} is there ({name} {version})");
            continue;
        }
        println!("nac-fetch: fetching {name} {version} ({licence}) from {url}");
        vendor.fetch(entry, &open).map_err(|error| format!("{name} {version} ({url}): {error}"))?;
        println!("nac-fetch: {place} is ready");
    }
    Ok(())
}

/// HTTPS only, also after redirects, with the certificates the system trusts: a company's proxy
/// may have its own. The time for a whole file is generous (QEMU for Windows is
/// 190 MB), but a server that stops sending can't hold up a build forever.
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
