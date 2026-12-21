//! Inspects NAC update packages and extracts what the emulator boots: the root filesystem images
//! (the production system's and the test software's), the update system seed (the update
//! kernel's initramfs), the update medium (the update's steps for the update system, with the
//! datastore and the packages they install), the persistence's resource package (which the
//! factory installs on a new unit) and, from a map update, the map image (the navigation folder
//! with the maps installed).
//!
//! ```text
//! nac-unpack info <package.tar>
//! nac-unpack (rootfs | tsw | update-system | medium | resources) <package.tar> (--key <key.pem> | --license <license.key> --device-key <device.key> | --fetch-key [--key-cache <dir>]) --out <file>
//! nac-unpack maps <map-package.tar> --out <file>
//! ```
//!
//! `--fetch-key` takes the published key for the package's version from `--key-cache` (default:
//! the output's directory), downloading it there if it's missing. `--license` with `--device-key`
//! unwraps a unit-specific license in memory using the unit's RSA device key.

use std::error::Error;
use std::ffi::OsString;
use std::io::Write;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use nac_firmware::{
    Artifact, DecryptionKey, KeySource, PackageKind, Progress, UpdatePackage, UpstreamKey,
    extract_maps,
};

const USAGE: &str = "usage: nac-unpack info <package.tar>
       nac-unpack (rootfs | tsw | update-system | medium | resources) <package.tar> \
       (--key <key.pem> | --license <license.key> --device-key <device.key> | --fetch-key [--key-cache <dir>]) --out <file>
       nac-unpack maps <map-package.tar> --out <file>";

enum Command {
    Info { package: PathBuf },
    Extract { what: Extract<KeySource>, package: PathBuf, out: PathBuf },
}

/// What `nac-unpack` extracts: an artifact of a firmware update, with the key `K` to it, or the
/// map image of a map update, whose payloads aren't encrypted.
enum Extract<K> {
    Firmware(Artifact, K),
    Maps,
}

impl Extract<KeySource> {
    /// Loads the key, where one is needed, for `package`.
    fn load_key(self, package: &UpdatePackage) -> nac_firmware::Result<Extract<DecryptionKey>> {
        Ok(match self {
            Extract::Firmware(artifact, source) => {
                Extract::Firmware(artifact, source.load(package.info())?)
            }
            Extract::Maps => Extract::Maps,
        })
    }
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
        Command::Extract { what, package, out } => {
            let package = open(&package)?;
            let what = what.load_key(&package)?;
            let started = Instant::now();
            let label = match &what {
                Extract::Firmware(artifact, _) => artifact.name(),
                Extract::Maps => "maps",
            };
            let mut shown = None;
            let progress = |Progress { done, total }| {
                let percent = done * 100 / total.max(1);
                if shown != Some(percent) {
                    shown = Some(percent);
                    eprint!("\rextracting {label}: {percent:3}%");
                    let _ = std::io::stderr().flush();
                }
                ControlFlow::Continue(())
            };
            let summary = match what {
                Extract::Firmware(artifact, key) => {
                    artifact.extract(&package, &key, &out, progress)?
                }
                Extract::Maps => {
                    let image = extract_maps(&package, &out, progress)?;
                    format!("{} files, map {}", image.files, image.map_path)
                }
            };
            eprintln!();
            println!(
                "{} ({summary}, verified) in {:.1} s",
                out.display(),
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
    // The artifact of a firmware update; `None` for the map image, which needs no key.
    let artifact = match command.to_str() {
        Some("info") if args.len() == 0 => return Ok(Command::Info { package }),
        Some("maps") => None,
        Some(name) => {
            let found = Artifact::ALL.into_iter().find(|artifact| artifact.name() == name);
            Some(found.ok_or(USAGE)?)
        }
        None => return Err(USAGE.into()),
    };
    let (mut key, mut license, mut device_key, mut fetch, mut cache, mut out) =
        (None, None, None, false, None, None);
    while let Some(flag) = args.next() {
        let mut value = || args.next().map(PathBuf::from).ok_or(USAGE);
        match flag.to_str() {
            Some("--key") => key = Some(value()?),
            Some("--license") => license = Some(value()?),
            Some("--device-key") => device_key = Some(value()?),
            Some("--fetch-key") => fetch = true,
            Some("--key-cache") => cache = Some(value()?),
            Some("--out") => out = Some(value()?),
            _ => return Err(format!("unexpected argument {flag:?}\n{USAGE}").into()),
        }
    }
    let out = out.ok_or(USAGE)?;
    let what = match (artifact, key, license, device_key, fetch, cache) {
        (None, None, None, None, false, None) => Extract::Maps,
        (Some(artifact), Some(path), None, None, false, None) => {
            Extract::Firmware(artifact, KeySource::File(path))
        }
        (Some(artifact), None, Some(license), Some(device_key), false, None) => {
            Extract::Firmware(artifact, KeySource::License { license, device_key })
        }
        (Some(artifact), None, None, None, true, cache) => {
            let cache_dir = cache.unwrap_or_else(|| directory_of(&out));
            Extract::Firmware(artifact, KeySource::Upstream { cache_dir })
        }
        _ => return Err(USAGE.into()),
    };
    Ok(Command::Extract { what, package, out })
}

fn directory_of(file: &Path) -> PathBuf {
    file.parent().map_or_else(|| PathBuf::from("."), Path::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Command, Box<dyn Error>> {
        parse_args(args.iter().map(OsString::from).collect())
    }

    #[test]
    fn parses_license_and_device_key_flags() {
        let cmd = parse(&[
            "rootfs",
            "update.tar",
            "--license",
            "unit.lic",
            "--device-key",
            "device.pem",
            "--out",
            "rootfs.ubifs",
        ])
        .unwrap();
        let Command::Extract {
            what: Extract::Firmware(Artifact::Rootfs, KeySource::License { license, device_key }),
            package,
            out,
        } = cmd
        else {
            panic!("expected firmware license extraction");
        };
        assert_eq!(package, Path::new("update.tar"));
        assert_eq!(license, Path::new("unit.lic"));
        assert_eq!(device_key, Path::new("device.pem"));
        assert_eq!(out, Path::new("rootfs.ubifs"));
    }

    #[test]
    fn rejects_incomplete_or_conflicting_license_flags() {
        assert!(parse(&["rootfs", "u.tar", "--license", "l.key", "--out", "r"]).is_err());
        assert!(parse(&["rootfs", "u.tar", "--device-key", "d.key", "--out", "r"]).is_err());
        assert!(
            parse(&[
                "rootfs",
                "u.tar",
                "--key",
                "k.pem",
                "--license",
                "l.key",
                "--device-key",
                "d.key",
                "--out",
                "r",
            ])
            .is_err()
        );
        assert!(
            parse(&[
                "rootfs",
                "u.tar",
                "--license",
                "l.key",
                "--device-key",
                "d.key",
                "--fetch-key",
                "--out",
                "r",
            ])
            .is_err()
        );
        assert!(
            parse(&[
                "maps",
                "m.tar",
                "--license",
                "l.key",
                "--device-key",
                "d.key",
                "--out",
                "m.img",
            ])
            .is_err()
        );
    }
}
