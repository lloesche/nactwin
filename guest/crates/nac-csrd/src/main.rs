//! nac-csrd: the link between the emulated Bluetooth and Wi-Fi chip's functions in the guest and
//! the chip, and the chip's lines.
//!
//! The chip runs on the host (the `nac-csr` crate). In the guest, its functions (our
//! `hydra_core` and `unifi_sdio` kernel modules, which the firmware loads and unloads to
//! power-cycle the chip) reach it through the chip link, a module of ours that stays loaded:
//! its device `/dev/nac-csr-link` gives one frame for the chip per read and takes one frame from
//! it per write. This daemon joins the device to the chip's virtio serial port, both ways, whole
//! frames at a time ([`nac_csr::link::Splitter`] cuts the host's stream into them).
//!
//! Without a host on the port, frames for the chip are dropped: the link's functions find out
//! when the chip connects (it says it has started afresh), and the link holds nothing meanwhile.
//! A frame the link refuses (not one the chip sends) is logged and dropped.
//!
//! It also holds the chip's end of its GPIO lines ([`lines`]): the chip is ready while it is out
//! of reset.

mod lines;

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

use guest_daemon::{Readiness, find_port, log, wait_readable, wait_writable};
use nac_csr::link::{HEADER, MAX_PAYLOAD, Splitter};
use nac_image::boot::CSR_PORT_NAME;

/// The chip link's device.
const LINK: &str = "/dev/nac-csr-link";
/// How often to look for a host while none is connected.
const RECONNECT_INTERVAL: Duration = Duration::from_millis(500);
/// How long a frame for the chip may wait for a connected host to take it.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            log!("{err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> io::Result<()> {
    let Some(port) = find_port(CSR_PORT_NAME)? else {
        return Err(io::Error::other(format!("no virtio port {CSR_PORT_NAME:?}: no chip")));
    };
    let port =
        OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(&port)?;
    let link = OpenOptions::new().read(true).write(true).open(LINK)?;
    lines::follow_reset(|err| log!("the chip's lines: {err}"))?;
    let (from_chip, to_link) = (port.try_clone()?, link.try_clone()?);
    thread::Builder::new().name("from chip".into()).spawn(move || {
        if let Err(err) = chip_to_link(&from_chip, &to_link) {
            log!("{CSR_PORT_NAME}: {err}");
        }
    })?;
    link_to_chip(&link, &port)
}

/// Carries the functions' frames to the chip, dropping those no host takes.
fn link_to_chip(link: &File, port: &File) -> io::Result<()> {
    let mut frame = vec![0; HEADER + MAX_PAYLOAD];
    loop {
        let read = match (&*link).read(&mut frame) {
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        send(port, &frame[..read])?;
    }
}

/// Writes one frame to the port, whole, unless no host is connected (or it doesn't take it in
/// time): then the rest is dropped, and the host's next connection starts afresh.
fn send(port: &File, frame: &[u8]) -> io::Result<()> {
    let mut rest = frame;
    while !rest.is_empty() {
        match (&*port).write(rest) {
            Ok(written) => rest = &rest[written..],
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                if wait_writable(port, SEND_TIMEOUT)? != Readiness::Ready {
                    return Ok(());
                }
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Carries the chip's frames to the link, whole; a stream that isn't frames is dropped until the
/// host connects again.
fn chip_to_link(port: &File, link: &File) -> io::Result<()> {
    let mut splitter = Splitter::default();
    let mut buffer = vec![0; 16 * 1024];
    let mut broken = false;
    loop {
        let read = match (&*port).read(&mut buffer) {
            // No host: a frame begun is void, and the next host starts afresh.
            Ok(0) => {
                splitter.reset();
                broken = false;
                thread::sleep(RECONNECT_INTERVAL);
                continue;
            }
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                if wait_readable(port, Duration::from_secs(60))? == Readiness::HungUp {
                    splitter.reset();
                    broken = false;
                    thread::sleep(RECONNECT_INTERVAL);
                }
                continue;
            }
            Err(err) => return Err(err),
        };
        if broken {
            continue;
        }
        match splitter.feed(&buffer[..read]) {
            Ok(frames) => frames.iter().for_each(|frame| deliver(link, frame)),
            Err(err) => {
                log!("{CSR_PORT_NAME}: {err}: dropped until the chip connects again");
                splitter.reset();
                broken = true;
            }
        }
    }
}

/// Hands one frame to the link; one it refuses is logged and dropped.
fn deliver(link: &File, frame: &[u8]) {
    if let Err(err) = (&*link).write_all(frame) {
        log!("{LINK}: a frame of kind {} refused: {err}", frame[0]);
    }
}
