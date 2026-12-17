//! Writes the NAC's writable partitions as tar archives, ready for `mkfs.ext4 -d <tar>`.
//!
//! ```text
//! nac-mkparts --rootfs <extracted rootfs> --out <dir>
//! ```
//!
//! Produces `<dir>/persist.tar` and `<dir>/rwdata.tar`.

use std::error::Error;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use nac_image::{Accounts, Partition};

const USAGE: &str = "usage: nac-mkparts --rootfs <extracted rootfs> --out <dir>";

struct Args {
    rootfs: PathBuf,
    out: PathBuf,
}

fn main() -> ExitCode {
    match parse_args().and_then(|args| run(&args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("nac-mkparts: {err}");
            let mut source = err.source();
            while let Some(cause) = source {
                eprintln!("  caused by: {cause}");
                source = cause.source();
            }
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> Result<(), Box<dyn Error>> {
    let accounts = Accounts::from_rootfs(&args.rootfs)
        .map_err(|e| format!("reading accounts from {}: {e}", args.rootfs.display()))?;
    std::fs::create_dir_all(&args.out)?;

    for partition in Partition::ALL {
        let path = args.out.join(format!("{}.tar", partition.name));
        let file = BufWriter::new(File::create(&path)?);
        partition.layout().write_tar(&accounts, file)?.flush()?;
        println!("{:<8} {} -> {}", partition.name, partition.mount_point, path.display());
    }
    Ok(())
}

fn parse_args() -> Result<Args, Box<dyn Error>> {
    let (mut rootfs, mut out) = (None, None);
    let mut args = std::env::args_os().skip(1);
    while let Some(flag) = args.next() {
        let slot = match flag.to_str() {
            Some("--rootfs") => &mut rootfs,
            Some("--out") => &mut out,
            Some("-h" | "--help") => return Err(USAGE.into()),
            _ => return Err(format!("unexpected argument {flag:?}\n{USAGE}").into()),
        };
        *slot = Some(PathBuf::from(args.next().ok_or(USAGE)?));
    }
    match (rootfs, out) {
        (Some(rootfs), Some(out)) => Ok(Args { rootfs, out }),
        _ => Err(USAGE.into()),
    }
}
