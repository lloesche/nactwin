//! The guest's end of a host link: a named virtio serial port.
//!
//! The port is there from boot, whether a host is connected or not. Without one, a read returns
//! nothing at once (an end of file, not a wait) and `poll` reports a hang-up, so the port is
//! looked at again every [`RECONNECT_INTERVAL`] instead. Writes can't go anywhere then: lines
//! for the host are dropped rather than queued, as they describe a moment that has passed (a
//! host that connects says `hello` and is told the current state). A host that goes away is
//! reported ([`HostEvent::HungUp`]): what it was holding (a finger on the screen) ends with it.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use nac_link::{Line, LineBuffer};

use crate::log;
use crate::poll::{Readiness, wait_readable};

/// Where the kernel lists virtio serial ports, each with its name.
const PORTS: &str = "/sys/class/virtio-ports";
/// How often to look for a host while none is connected.
const RECONNECT_INTERVAL: Duration = Duration::from_millis(500);

/// What the host link brings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostEvent<'a> {
    /// A line the host sent, without its newline.
    Line(&'a str),
    /// The host that was connected has gone.
    HungUp,
}

/// An open host link.
pub struct HostPort {
    port: Arc<File>,
}

impl HostPort {
    /// Opens the port named `name` and passes what the host does to `receive`, on a thread of
    /// its own; lines that aren't text are logged and skipped. `None` if the machine has no
    /// such port.
    pub fn open(
        name: &str,
        receive: impl Fn(HostEvent) + Send + 'static,
    ) -> io::Result<Option<Self>> {
        let Some(path) = find_port(name)? else { return Ok(None) };
        let port =
            OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(&path)?;
        let port = Arc::new(port);
        let reader = Arc::clone(&port);
        let link = name.to_owned();
        thread::Builder::new().name(link.clone()).spawn(move || {
            if let Err(err) = listen(&reader, receive) {
                log!("the {link} link failed: {err}");
            }
        })?;
        Ok(Some(Self { port }))
    }

    /// Sends `line` (newline included) to the host if one is connected.
    pub fn send(&self, line: &str) {
        match (&*self.port).write_all(line.as_bytes()) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
            Err(err) => log!("sending {:?} to the host: {err}", line.trim_end()),
        }
    }
}

/// The device of the virtio serial port named `name` (`/dev/vport<n>p<m>`), if the machine has
/// one.
pub fn find_port(name: &str) -> io::Result<Option<PathBuf>> {
    if !Path::new(PORTS).exists() {
        return Ok(None);
    }
    for entry in fs::read_dir(PORTS)? {
        let entry = entry?;
        let port_name = fs::read_to_string(entry.path().join("name")).unwrap_or_default();
        if port_name.trim_end() == name {
            return Ok(Some(Path::new("/dev").join(entry.file_name())));
        }
    }
    Ok(None)
}

fn listen(port: &File, receive: impl Fn(HostEvent)) -> io::Result<()> {
    let mut lines = LineBuffer::default();
    let mut buffer = [0; 1024];
    // A host has sent something since the link was last found without one.
    let mut connected = false;

    loop {
        match (&*port).read(&mut buffer) {
            Ok(0) => hung_up(&mut connected, &mut lines, &receive),
            Ok(read) => {
                connected = true;
                for line in lines.push(&buffer[..read]) {
                    match line {
                        Line::Text(text) => receive(HostEvent::Line(&text)),
                        Line::Invalid => log!("the host sent an invalid line"),
                    }
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) if err.kind() != io::ErrorKind::WouldBlock => return Err(err),
            // A host is connected and has nothing to say yet.
            Err(_) => match wait_readable(port, Duration::from_secs(60))? {
                Readiness::HungUp => hung_up(&mut connected, &mut lines, &receive),
                Readiness::Ready | Readiness::TimedOut => {}
            },
        }
    }
}

/// No host is connected: one that was is reported gone, a partial line from it is void, and
/// the next is looked for in a while.
fn hung_up(connected: &mut bool, lines: &mut LineBuffer, receive: &impl Fn(HostEvent)) {
    if std::mem::take(connected) {
        receive(HostEvent::HungUp);
    }
    lines.reset();
    thread::sleep(RECONNECT_INTERVAL);
}
