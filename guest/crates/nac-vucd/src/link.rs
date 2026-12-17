//! The guest's end of the VUC link: the virtio serial port the host's vehicle connects to.
//!
//! The port is there from boot, whether a host is connected or not. Without one, a read returns
//! nothing at once (an end of file, not a wait) and `poll` reports a hang-up, so the link
//! looks for a host every [`RECONNECT_INTERVAL`] instead. Writes can't go anywhere then:
//! messages for the host are dropped rather than queued, as they describe a moment that has
//! passed (a host that connects says `hello` and is told the current state).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use nac_vuc::protocol::{GuestMessage, HostMessage, Line, LineBuffer};

use crate::log;
use crate::sys::{Readiness, wait_readable};

/// Where the kernel lists virtio serial ports, each with its name.
const PORTS: &str = "/sys/class/virtio-ports";
/// How often to look for a host while none is connected.
const RECONNECT_INTERVAL: Duration = Duration::from_millis(500);

pub struct Link {
    port: Arc<File>,
}

impl Link {
    /// Opens the port named `name` and passes what the host sends to `receive`, on a thread of
    /// its own. `None` if the machine has no such port.
    pub fn open(
        name: &str,
        receive: impl Fn(HostMessage) + Send + 'static,
    ) -> io::Result<Option<Self>> {
        let Some(path) = find_port(name)? else { return Ok(None) };
        let port =
            OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(&path)?;
        let port = Arc::new(port);
        let reader = Arc::clone(&port);
        thread::Builder::new().name("link".into()).spawn(move || {
            if let Err(err) = listen(&reader, receive) {
                log!("the VUC link failed: {err}");
            }
        })?;
        Ok(Some(Self { port }))
    }

    /// Sends a message to the host if one is connected.
    pub fn send(&self, message: &GuestMessage) {
        match (&*self.port).write_all(message.line().as_bytes()) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
            Err(err) => log!("sending {message} to the host: {err}"),
        }
    }
}

/// The device of the virtio port named `name`.
fn find_port(name: &str) -> io::Result<Option<PathBuf>> {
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

fn listen(port: &File, receive: impl Fn(HostMessage)) -> io::Result<()> {
    let mut lines = LineBuffer::default();
    let mut buffer = [0; 1024];

    loop {
        match (&*port).read(&mut buffer) {
            Ok(0) => hung_up(&mut lines),
            Ok(read) => {
                for line in lines.push(&buffer[..read]) {
                    let Line::Text(text) = line else {
                        log!("the host sent an invalid line");
                        continue;
                    };
                    match HostMessage::parse(&text) {
                        Ok(Some(message)) => receive(message),
                        Ok(None) => log!("ignoring {text:?} from the host"),
                        Err(err) => log!("from the host: {err}"),
                    }
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) if err.kind() != io::ErrorKind::WouldBlock => return Err(err),
            // A host is connected and has nothing to say yet.
            Err(_) => match wait_readable(port, Duration::from_secs(60))? {
                Readiness::HungUp => hung_up(&mut lines),
                Readiness::Readable | Readiness::TimedOut => {}
            },
        }
    }
}

/// No host is connected: a partial line from the last one is void, and the next is looked for
/// in a while.
fn hung_up(lines: &mut LineBuffer) {
    lines.reset();
    thread::sleep(RECONNECT_INTERVAL);
}
