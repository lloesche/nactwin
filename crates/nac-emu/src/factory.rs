//! The factory in the machine: where QEMU and the factory station ([`nac_factory`]) meet, in a
//! start that loads the unit in the factory.
//!
//! The unit's factory link is its USB port as an Ethernet gadget; QEMU has no USB device
//! controller for the board, so the emulated unit's is a virtio network device with the
//! address the update system names `usb0` by ([`FACTORY_LINK_MAC`]). Its other end is a
//! `stream` netdev, a TCP port on the loopback interface that QEMU serves and the station
//! connects to: no other network, so the unit reaches the factory server and nothing else.

use std::fs::{self, File};
use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::Path;

use nac_factory::{Files, Station};
use nac_image::boot::FACTORY_LINK_MAC;

/// A free port for the link, picked at every factory start: only the station uses it.
pub(crate) fn free_port() -> io::Result<u16> {
    Ok(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port())
}

/// The QEMU arguments giving the unit its factory link, served at `port`.
pub(crate) fn qemu_args(port: u16) -> Vec<String> {
    [
        "-netdev",
        &format!("stream,id=factory,server=on,addr.type=inet,addr.host=127.0.0.1,addr.port={port}"),
        "-device",
        &format!("virtio-net-pci,netdev=factory,mac={FACTORY_LINK_MAC}"),
    ]
    .map(str::to_owned)
    .into()
}

/// Starts the factory station on the link QEMU serves at `port`, serving the factory's script
/// for the persistence's resource package `resources` (by its file name), logging to `log`.
pub(crate) fn start(port: u16, resources: &Path, log: File) -> io::Result<Station> {
    let name = resources
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::other(format!("{}: no file name", resources.display())))?;
    let files = Files::for_update(name, fs::read(resources)?);
    Ok(Station::start(SocketAddr::from((Ipv4Addr::LOCALHOST, port)), files, log))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_link_is_a_network_device_with_the_factory_links_address() {
        let args = qemu_args(4711);
        assert_eq!(
            args,
            [
                "-netdev",
                "stream,id=factory,server=on,addr.type=inet,addr.host=127.0.0.1,addr.port=4711",
                "-device",
                "virtio-net-pci,netdev=factory,mac=52:54:00:fa:c7:04",
            ]
        );
    }
}
