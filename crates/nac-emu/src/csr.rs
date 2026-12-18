//! The Bluetooth and Wi-Fi chip in the machine: where QEMU and the chip ([`nac_csr`]) meet.
//!
//! The chip is a host-side program, like the telematics box. Its driver in the guest (our
//! `hydra_core` kernel module) reaches it through a virtio serial port named
//! [`CSR_PORT_NAME`], which QEMU serves on a loopback port only the chip uses. The chip
//! connects once QEMU listens and serves the link until QEMU ends it: each start of the machine
//! (see [`crate::start`]) runs its own. The driver resets the chip when it loads.

use std::fs::File;
use std::io::{self, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::panic::{self, AssertUnwindSafe};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nac_iio::hwinfo::key;
use nac_image::boot::CSR_PORT_NAME;

/// How long QEMU may take to listen on the chip's port, and to listen again after a link broke
/// (unless it has ended).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
const RECONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// The loopback port of the chip link, a free one picked at every start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CsrPort(pub u16);

impl CsrPort {
    pub fn free() -> io::Result<Self> {
        Ok(Self(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port()))
    }
}

/// The QEMU arguments giving the chip its link (on the machine's virtio serial bus).
pub(crate) fn qemu_args(port: CsrPort) -> Vec<String> {
    vec![
        "-chardev".into(),
        format!("socket,id=csr,host=127.0.0.1,port={},server=on,wait=off", port.0),
        "-device".into(),
        format!("virtserialport,chardev=csr,name={CSR_PORT_NAME}"),
    ]
}

/// Runs the chip on its link, logging to `log`, on a thread of its own that ends with QEMU. The
/// chip's Bluetooth address is the unit's, from its hardware info (`BT_MACADDR`). A link that
/// breaks (a stream that isn't the link) is connected again, to a chip started afresh.
pub(crate) fn start(port: CsrPort, mut log: File) -> io::Result<JoinHandle<()>> {
    let address = bluetooth_address();
    thread::Builder::new().name("CSR9300".into()).spawn(move || {
        let mut line = |text: String| {
            let _ = writeln!(log, "{text}");
        };
        // Why the last link ended, if it broke: QEMU ending breaks it too.
        let mut broken: Option<io::Error> = None;
        let ended = loop {
            let timeout = if broken.is_some() { RECONNECT_TIMEOUT } else { CONNECT_TIMEOUT };
            let link = match (connect(port, timeout), broken.take()) {
                (Ok(link), None) => link,
                (Ok(link), Some(err)) => {
                    line(format!("the chip link broke ({err}): the chip starts afresh"));
                    link
                }
                (Err(_), Some(err)) => break format!("the chip link closed ({err})"),
                (Err(err), None) => break format!("the chip link failed: {err}"),
            };
            let served = panic::catch_unwind(AssertUnwindSafe(|| {
                let reader = link.try_clone()?;
                nac_csr::runner::run(reader, link, address, &mut line)
            }));
            match served {
                Ok(Ok(())) => break "the chip link closed".to_string(),
                Ok(Err(err)) => broken = Some(err),
                Err(_) => break "the chip failed".to_string(),
            }
        };
        line(ended);
    })
}

/// The chip's Bluetooth address, most significant byte first, as the hardware info holds it.
fn bluetooth_address() -> [u8; 6] {
    let info = nac_image::factory::hwinfo();
    let stored = info.get(key::BT_MACADDR).and_then(|address| <[u8; 6]>::try_from(address).ok());
    stored.expect("the hardware info has a Bluetooth address")
}

/// Connects to QEMU's end of the link, retrying for up to `timeout` while QEMU starts.
fn connect(port: CsrPort, timeout: Duration) -> io::Result<TcpStream> {
    let deadline = Instant::now() + timeout;
    loop {
        match TcpStream::connect((Ipv4Addr::LOCALHOST, port.0)) {
            Ok(stream) => return Ok(stream),
            Err(err) if Instant::now() >= deadline => return Err(err),
            Err(_) => thread::sleep(Duration::from_millis(200)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One source for the unit's Bluetooth address: its hardware info.
    #[test]
    fn the_chip_has_the_units_bluetooth_address() {
        let info = nac_image::factory::hwinfo();
        assert_eq!(info.get(key::BT_MACADDR), Some(&bluetooth_address()[..]));
    }

    #[test]
    fn the_chip_has_a_named_port_of_its_own() {
        let args = qemu_args(CsrPort(4611));
        assert_eq!(
            args,
            [
                "-chardev",
                "socket,id=csr,host=127.0.0.1,port=4611,server=on,wait=off",
                "-device",
                "virtserialport,chardev=csr,name=nac-csr"
            ]
        );
    }
}
