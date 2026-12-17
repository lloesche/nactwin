//! A message device served with CUSE: `/dev/cuse` carries the kernel's requests in and the
//! answers out; [`MessageDevice`] decides what they are.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use nac_vuc::cuse::{Operation, REQUEST_BUFFER, Request};
use nac_vuc::device::{DeviceEvent, MessageDevice};

use crate::log;

/// The kernel's CUSE channel.
const CUSE: &str = "/dev/cuse";
/// How long the device node may take to appear after the kernel has created the device.
const NODE_TIMEOUT: Duration = Duration::from_secs(5);

/// A device being served. Its requests are handled on a thread of its own, which reports what
/// the firmware does through `report`.
pub struct Server {
    cuse: Arc<File>,
    device: Arc<Mutex<MessageDevice>>,
}

impl Server {
    /// Creates `/dev/<name>` for `device` and serves it. Returns once the device node exists.
    pub fn start(
        device: MessageDevice,
        report: impl Fn(DeviceEvent) + Send + 'static,
    ) -> io::Result<Self> {
        let name = device.name().to_owned();
        let cuse = Arc::new(OpenOptions::new().read(true).write(true).open(CUSE)?);
        let server = Server { cuse, device: Arc::new(Mutex::new(device)) };
        let mut buffer = vec![0; REQUEST_BUFFER];
        let request = server.next_request(&mut buffer)?;
        if !matches!(request.operation, Operation::Init { .. }) {
            return Err(io::Error::other(format!("CUSE began with {request:?}, not its init")));
        }
        server.handle(&request, &report)?;
        wait_for_node(&Path::new("/dev").join(&name))?;

        let (cuse, device) = (Arc::clone(&server.cuse), Arc::clone(&server.device));
        let worker = Server { cuse, device };
        thread::Builder::new().name(name.clone()).spawn(move || {
            if let Err(err) = worker.serve(&mut buffer, &report) {
                // The firmware can't reopen the device: without it there is no VUC.
                log!("/dev/{name}: {err}");
                std::process::exit(1);
            }
        })?;
        Ok(server)
    }

    /// Sends a frame to the device's readers.
    pub fn send(&self, frame: &[u8]) -> io::Result<()> {
        let mut device = self.device.lock().unwrap_or_else(PoisonError::into_inner);
        self.answer(device.send(frame))
    }
    /// Sends a frame to the reader with the open handle `handle` alone.
    pub fn send_to(&self, handle: u64, frame: &[u8]) -> io::Result<()> {
        let mut device = self.device.lock().unwrap_or_else(PoisonError::into_inner);
        self.answer(device.send_to(handle, frame))
    }

    fn serve(&self, buffer: &mut [u8], report: &impl Fn(DeviceEvent)) -> io::Result<()> {
        loop {
            let request = self.next_request(buffer)?;
            self.handle(&request, report)?;
        }
    }

    fn next_request<'a>(&self, buffer: &'a mut [u8]) -> io::Result<Request<'a>> {
        let read = loop {
            match (&*self.cuse).read(buffer) {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                // A request the kernel has withdrawn meanwhile.
                Err(err) if err.raw_os_error() == Some(libc::ENOENT) => continue,
                result => break result?,
            }
        };
        Request::parse(&buffer[..read]).map_err(io::Error::other)
    }

    fn handle(&self, request: &Request, report: &impl Fn(DeviceEvent)) -> io::Result<()> {
        let outcome = {
            let mut device = self.device.lock().unwrap_or_else(PoisonError::into_inner);
            let outcome = device.handle(request);
            self.answer(outcome.answers)?;
            outcome.events
        };
        outcome.into_iter().for_each(report);
        Ok(())
    }

    /// Writes answers to the kernel, one write each.
    fn answer(&self, answers: Vec<Vec<u8>>) -> io::Result<()> {
        for answer in answers {
            match (&*self.cuse).write(&answer) {
                // The request was interrupted and withdrawn meanwhile: its answer is moot.
                Err(err) if err.raw_os_error() == Some(libc::ENOENT) => {}
                Err(err) => return Err(err),
                Ok(_) => {}
            }
        }
        Ok(())
    }
}

/// Waits for the kernel's device node (devtmpfs) to appear.
fn wait_for_node(node: &Path) -> io::Result<()> {
    let deadline = Instant::now() + NODE_TIMEOUT;
    while !node.exists() {
        if Instant::now() > deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{} didn't appear", node.display()),
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}
