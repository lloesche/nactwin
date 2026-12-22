//! `nac-mfi`: connects a chip in software to a running emulator, for test runs without the app.

use std::error::Error;
use std::net::SocketAddr;
use std::process::ExitCode;

use nac_mfi::host::ChipLink;
use nac_mfi::software::{Certificate, Identity, PrivateKey, SoftwareChip};
use zeroize::Zeroizing;

const USAGE: &str = "\
usage: nac-mfi <address> <key> <certificate>

Serves the Apple authentication chip of the emulator whose chip link is at <address> (nac-boot
prints it) until stopped. <key> is your own private key (PKCS#8, DER), <certificate> the
certificate for it (PKCS#7, DER).";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [address, key, certificate] = &args[..] else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match serve(address, key, certificate) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("nac-mfi: {err}");
            ExitCode::FAILURE
        }
    }
}

fn serve(address: &str, key: &str, certificate: &str) -> Result<(), Box<dyn Error>> {
    let address: SocketAddr = address.parse()?;
    let key = PrivateKey::from_pkcs8(&Zeroizing::new(read(key)?))?;
    let identity = Identity::new(key, Certificate::from_pkcs7(&read(certificate)?)?)?;
    println!("serving a chip with an {} key at {address}", identity.key());
    let _link = ChipLink::spawn(address, Box::new(SoftwareChip::new(identity)));
    loop {
        std::thread::park();
    }
}

fn read(path: &str) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|err| format!("{path}: {err}"))
}
