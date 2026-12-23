//! nac-usbd: the cable at the head unit's USB port while the unit is a USB device.
//!
//! For wired CarPlay the firmware takes the device role (it writes `1` to the OTG controller's
//! role input, [`ROLE`]) and presents its gadget, which the kernel puts on a virtual device
//! controller ([`CONTROLLER`], the kernel's `usbip-vudc`). That controller speaks USB/IP over a
//! socket it is handed. This daemon hands it one while the unit has the device role and a host is
//! on the gadget link, and carries the bytes between the two (see [`nac_link::gadget_link`]).
//! When the role goes back or the host leaves, it closes the socket: the gadget sees its cable
//! pulled. The unit is a USB host again then, and also if no host comes in time. None of the
//! firmware's programs writes that, so on the unit it has to be the controller's doing; here it is
//! this daemon's.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use guest_daemon::{
    Readiness, Wait, context, find_port, log, notify_ready, wait_any, wait_readable, wait_writable,
};
use nac_image::boot::USB_GADGET_PORT_NAME;
use nac_link::gadget_link::{Frame, Splitter};

/// The role the firmware asks for: `1` to be a USB device, `0` to be a host.
const ROLE: &str = "/sys/bus/platform/devices/ci_hdrc.0/inputs/usbmode";
/// The virtual device controller, which takes a connected socket's descriptor here.
const CONTROLLER: &str = "/sys/bus/platform/devices/usbip-vudc.0/usbip_sockfd";
/// How often to look for a host while none is on the link.
const HOST_INTERVAL: Duration = Duration::from_millis(500);
/// How often to try to connect the gadget while the unit has the device role: the firmware may
/// take the role before its gadget is there.
const GADGET_INTERVAL: Duration = Duration::from_millis(50);
/// How long the unit may have the device role without a connection between a host and its gadget.
/// The firmware itself gives up after four seconds, without taking the role back.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long to wait when nothing is due.
const IDLE: Duration = Duration::from_secs(60);
/// How long the host may take to read what the gadget sends.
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
    let Some(port) = find_port(USB_GADGET_PORT_NAME)? else {
        notify_ready();
        log!("no virtio port {USB_GADGET_PORT_NAME:?}: the unit's gadget has no host");
        return Ok(());
    };
    let port = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&port)
        .map_err(context(port.display()))?;
    let role = File::open(ROLE).map_err(context(ROLE))?;
    notify_ready();
    Cable { port, role, frames: Splitter::default(), gadget: None, sessions: 0, waiting: None }
        .serve()
}

/// The gadget while it is connected.
struct Gadget {
    session: u32,
    socket: UnixStream,
}

/// Both ends of the cable.
struct Cable {
    /// The host's end: the gadget link.
    port: File,
    role: File,
    frames: Splitter,
    gadget: Option<Gadget>,
    /// The sessions there have been; the latest one's number.
    sessions: u32,
    /// Since when the unit has had the device role without a connection.
    waiting: Option<Instant>,
}

impl Cable {
    fn serve(mut self) -> io::Result<()> {
        loop {
            // Reading the role also arms the wait for its next change.
            let device = self.device_role()?;
            if !device {
                self.disconnect("the unit is a USB host again")?;
            } else if self.gadget.is_none() {
                self.connect()?;
            }
            let timeout = if device && self.gadget.is_none() {
                if self.waiting.get_or_insert_with(Instant::now).elapsed() >= CONNECT_TIMEOUT {
                    log!("no host for the gadget: the unit is a USB host again");
                    be_host()?;
                }
                GADGET_INTERVAL
            } else {
                self.waiting = None;
                IDLE
            };
            let mut waits = vec![Wait::readable(&self.port), Wait::changed(&self.role)];
            waits.extend(self.gadget.as_ref().map(|gadget| Wait::readable(&gadget.socket)));
            let found = wait_any(&waits, timeout)?;
            if found.get(2).is_some_and(|gadget| *gadget != Readiness::TimedOut) {
                self.relay_from_gadget()?;
            }
            match found[0] {
                Readiness::Ready => self.relay_from_host()?,
                Readiness::HungUp => self.host_gone()?,
                Readiness::TimedOut => {}
            }
        }
    }

    fn device_role(&mut self) -> io::Result<bool> {
        let mut text = String::new();
        self.role.rewind()?;
        self.role.read_to_string(&mut text).map_err(context(ROLE))?;
        Ok(text.trim() == "1")
    }

    /// Hands the controller a socket, if a host and the gadget are there to be connected.
    fn connect(&mut self) -> io::Result<()> {
        if wait_readable(&self.port, Duration::ZERO)? == Readiness::HungUp {
            return self.host_gone();
        }
        let (ours, controllers) = UnixStream::pair()?;
        // It refuses while no gadget is bound to it, or the last connection isn't wound up yet.
        if fs::write(CONTROLLER, controllers.as_raw_fd().to_string()).is_err() {
            return Ok(());
        }
        ours.set_nonblocking(true)?;
        self.sessions = self.sessions.wrapping_add(1);
        let session = self.sessions;
        log!("the unit is a USB device: gadget connected (session {session})");
        self.gadget = Some(Gadget { session, socket: ours });
        self.send(&Frame::connected(session))
    }

    /// Closes the gadget's connection and tells the host.
    fn disconnect(&mut self, why: &str) -> io::Result<()> {
        let Some(Gadget { session, .. }) = self.gadget.take() else { return Ok(()) };
        log!("gadget disconnected: {why} (session {session})");
        be_host()?;
        self.send(&Frame::disconnected(session))
    }

    fn relay_from_gadget(&mut self) -> io::Result<()> {
        let Some(gadget) = &self.gadget else { return Ok(()) };
        let mut buffer = [0; 32 * 1024];
        match (&gadget.socket).read(&mut buffer) {
            Ok(0) => self.disconnect("the gadget is gone"),
            Ok(read) => {
                let frames = Frame::data(gadget.session, &buffer[..read]);
                self.send(&frames)
            }
            Err(err) if would_wait(&err) => Ok(()),
            Err(err) => self.disconnect(&err.to_string()),
        }
    }

    fn relay_from_host(&mut self) -> io::Result<()> {
        let mut buffer = [0; 32 * 1024];
        let read = match (&self.port).read(&mut buffer) {
            Ok(0) => return self.host_gone(),
            Ok(read) => read,
            Err(err) if would_wait(&err) => return Ok(()),
            Err(err) => return Err(context(USB_GADGET_PORT_NAME)(err)),
        };
        // A host that sends anything else is no host of ours; systemd starts us afresh.
        for frame in self.frames.push(&buffer[..read]).map_err(io::Error::other)? {
            if let Frame::Data { session, bytes } = frame
                && let Some(gadget) = self.gadget.as_mut().filter(|now| now.session == session)
                && let Err(err) = send_all(&gadget.socket, &bytes)
            {
                self.disconnect(&err.to_string())?;
            }
        }
        Ok(())
    }

    /// No host is on the link: the cable is pulled, and the next host is looked for in a while.
    fn host_gone(&mut self) -> io::Result<()> {
        self.frames = Splitter::default();
        self.disconnect("no host on the link")?;
        thread::sleep(HOST_INTERVAL);
        Ok(())
    }

    /// Sends frames to the host, dropping them if none takes them.
    fn send(&self, frames: &[u8]) -> io::Result<()> {
        let mut rest = frames;
        while !rest.is_empty() {
            match (&self.port).write(rest) {
                Ok(written) => rest = &rest[written..],
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    match wait_writable(&self.port, SEND_TIMEOUT)? {
                        Readiness::Ready => {}
                        Readiness::HungUp => return Ok(()),
                        // Part of a frame is sent: the stream can't go on.
                        Readiness::TimedOut => return Err(io::ErrorKind::TimedOut.into()),
                    }
                }
                Err(err) => return Err(context(USB_GADGET_PORT_NAME)(err)),
            }
        }
        Ok(())
    }
}

/// Takes the device role back.
fn be_host() -> io::Result<()> {
    fs::write(ROLE, "0").map_err(context(ROLE))
}

/// Writes all of `bytes` to the controller, which always reads.
fn send_all(mut socket: &UnixStream, bytes: &[u8]) -> io::Result<()> {
    let mut rest = bytes;
    while !rest.is_empty() {
        match socket.write(rest) {
            Ok(written) => rest = &rest[written..],
            Err(err) if would_wait(&err) => {
                if wait_any(&[Wait::writable(socket)], SEND_TIMEOUT)?[0] == Readiness::TimedOut {
                    return Err(io::ErrorKind::TimedOut.into());
                }
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn would_wait(err: &io::Error) -> bool {
    matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted)
}
