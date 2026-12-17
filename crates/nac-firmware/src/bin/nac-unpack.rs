//! Inspects NAC update packages and extracts their root filesystem image.
//!
//! ```text
//! nac-unpack info <package.tar>
//! nac-unpack rootfs <package.tar> (--key <key.pem> | --fetch-key [--key-cache <dir>]) --out <file>
//! ```
//!
//! `--fetch-key` takes the published key for the package's version from `--key-cache` (default:
//! the output's directory), downloading it there if it's missing.

use std::error::Error;
use std::ffi::OsString;
use std::io::Write;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use nac_firmware::{KeySource, PackageKind, Progress, UpdatePackage, UpstreamKey, extract_rootfs};

const USAGE: &str = "usage: nac-unpack info <package.tar>\n       \
    nac-unpack rootfs <package.tar> (--key <key.pem> | --fetch-key [--key-cache <dir>]) --out <file>";

enum Command {
    Info { package: PathBuf },
    Rootfs { package: PathBuf, key: KeySource, out: PathBuf },
}

fn main() -> ExitCode {
    match parse_args(std::env::args_os().skip(1).collect()).and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("nac-unpack: {err}");
            let mut source = err.source();
            while let Some(cause) = source {
                eprintln!("  caused by: {cause}");
                source = cause.source();
            }
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<(), Box<dyn Error>> {
    match command {
        Command::Info { package } => info(&open(&package)?),
        Command::Rootfs { package, key, out } => {
            let package = open(&package)?;
            let key = key.load(package.info())?;
            let started = Instant::now();
            let mut shown = None;
            let len = extract_rootfs(&package, &key, &out, |Progress { done, total }| {
                let percent = done * 100 / total.max(1);
                if shown != Some(percent) {
                    shown = Some(percent);
                    eprint!("\rextracting rootfs: {percent:3}%");
                    let _ = std::io::stderr().flush();
                }
                ControlFlow::Continue(())
            })?;
            eprintln!();
            println!(
                "{} ({} bytes, verified) in {:.1} s",
                out.display(),
                len,
                started.elapsed().as_secs_f64()
            );
            Ok(())
        }
    }
}

fn open(path: &Path) -> Result<UpdatePackage, String> {
    UpdatePackage::open(path).map_err(|e| format!("opening {}: {e}", path.display()))
}

fn info(package: &UpdatePackage) -> Result<(), Box<dyn Error>> {
    let info = package.info();
    let media = package.media_version();
    let kind = match package.kind() {
        PackageKind::Firmware => "firmware",
        PackageKind::Map => "map",
        PackageKind::Other => "other",
    };
    println!("update     {} ({kind})", info.update_type);
    println!("version    {}", info.version);
    println!("provider   {}", info.provider);
    println!("ECU types  {}", info.ecu_types.join(", "));
    println!("media ID   {} (built {})", info.media_id, media.creation_date);
    println!("encrypted  {}", if media.is_encrypted() { "yes" } else { "no" });
    if media.is_encrypted() {
        match UpstreamKey::for_update(info) {
            Ok(key) => println!("key        {}", key.url()),
            Err(err) => println!("key        {err}"),
        }
    }

    println!("\npayloads");
    for payload in package.payloads() {
        let payload = payload?;
        let parts = match payload.parts().len() {
            1 => String::new(),
            n => format!(" ({n} parts)"),
        };
        println!("  {:>10}  {}{parts}", megabytes(payload.stored_size()), payload.path());
    }

    let maps: Vec<_> = package.map_packages().collect();
    if !maps.is_empty() {
        println!("\nmap databases");
        for map in maps {
            println!("  {:>10}  {}", megabytes(map.size()), map.path());
        }
    }
    Ok(())
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1e6)
}

fn parse_args(args: Vec<OsString>) -> Result<Command, Box<dyn Error>> {
    let mut args = args.into_iter();
    let command = args.next().ok_or(USAGE)?;
    let package = PathBuf::from(args.next().ok_or(USAGE)?);
    match command.to_str() {
        Some("info") if args.len() == 0 => Ok(Command::Info { package }),
        Some("rootfs") => {
            let (mut key, mut fetch, mut cache, mut out) = (None, false, None, None);
            while let Some(flag) = args.next() {
                let mut value = || args.next().map(PathBuf::from).ok_or(USAGE);
                match flag.to_str() {
                    Some("--key") => key = Some(value()?),
                    Some("--fetch-key") => fetch = true,
                    Some("--key-cache") => cache = Some(value()?),
                    Some("--out") => out = Some(value()?),
                    _ => return Err(format!("unexpected argument {flag:?}\n{USAGE}").into()),
                }
            }
            let out = out.ok_or(USAGE)?;
            let key = match (key, fetch) {
                (Some(path), false) if cache.is_none() => KeySource::File(path),
                (None, true) => {
                    let cache_dir = cache.unwrap_or_else(|| directory_of(&out));
                    KeySource::Upstream { cache_dir }
                }
                _ => return Err(USAGE.into()),
            };
            Ok(Command::Rootfs { package, key, out })
        }
        _ => Err(USAGE.into()),
    }
}

fn directory_of(file: &Path) -> PathBuf {
    file.parent().map_or_else(|| PathBuf::from("."), Path::to_owned)
}
