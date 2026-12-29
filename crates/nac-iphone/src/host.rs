//! A USB host for one device behind USB/IP: requests to it and what it answers.
//!
//! Both of the bridge's devices are used through [`UsbDevice`]: the iPhone, over a connection to
//! the host's USB/IP server, and the unit's gadget, over the gadget link. A request returns a
//! [`Transfer`] to wait for, so several can be under way on an endpoint at once; the device
//! completes those of one endpoint in order.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use nac_link::usb_descriptor::{
    Configuration, DescriptorError, configuration_total_length, parse_configuration,
};
use nac_link::usbip::{
    ClientError, CmdSubmit, Direction, UsbIpReply, encode_cmd_submit, read_reply,
};
use nac_link::usbredir::Setup;

/// How long a device may take to answer a control request.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
/// How long after a device's requests began to fail its server may take to close the connection.
const LEAVE_GRACE: Duration = Duration::from_millis(500);
const LEAVE_POLL: Duration = Duration::from_millis(20);

const GET_DESCRIPTOR: u8 = 0x06;
const SET_CONFIGURATION: u8 = 0x09;
const SET_INTERFACE: u8 = 0x0b;
const DESCRIPTOR_DEVICE: u16 = 0x0100;
const DESCRIPTOR_CONFIGURATION: u16 = 0x0200;
const DESCRIPTOR_STRING: u16 = 0x0300;
const LANGUAGE_ENGLISH: u16 = 0x0409;

/// Why a request to a USB device failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum UsbError {
    #[error("the USB device refused the request")]
    Stalled,
    #[error("the USB request failed (status {0})")]
    Failed(i32),
    #[error("the USB device didn't answer in time")]
    TimedOut,
    #[error("the USB device is gone")]
    Gone,
    #[error("the USB device's descriptors: {0}")]
    Descriptors(String),
}

type Completion = Result<Vec<u8>, UsbError>;

/// A request under way.
#[must_use]
pub struct Transfer(Receiver<Completion>);

impl Transfer {
    /// Waits for the request to complete: the data an IN request received, nothing for an OUT one.
    /// `None` if it is still under way after `timeout`; it can be waited for again.
    pub fn wait(&self, timeout: Duration) -> Result<Option<Vec<u8>>, UsbError> {
        match self.0.recv_timeout(timeout) {
            Ok(completion) => completion.map(Some),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(UsbError::Gone),
        }
    }
}

/// The requests under way, by sequence number. `None` once the device is gone.
type Pending = Option<HashMap<u32, Sender<Completion>>>;

struct Shared {
    device_id: u32,
    /// The device's end to write to, and the last sequence number's upper bits.
    writer: Mutex<(Box<dyn Write + Send>, u32)>,
    pending: Mutex<Pending>,
    /// The connection ended because the device left, not by a failure.
    left: AtomicBool,
}

/// A USB device behind USB/IP, used as its host. Clones are the same device.
#[derive(Clone)]
pub struct UsbDevice(Arc<Shared>);

impl UsbDevice {
    /// The device `device_id` on a USB/IP conversation. A thread of its own reads the answers
    /// until `reader` ends, which the owner of the connection brings about by closing it.
    pub fn new(
        mut reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        device_id: u32,
    ) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            device_id,
            writer: Mutex::new((Box::new(writer), 0)),
            pending: Mutex::new(Some(HashMap::new())),
            left: AtomicBool::new(false),
        });
        let answers = Arc::clone(&shared);
        thread::Builder::new().name("usb-host".into()).spawn(move || {
            loop {
                match read_reply(&mut reader) {
                    Ok(reply) => answers.complete(reply),
                    Err(err) => {
                        log::debug!("usb: the device's answers ended: {err}");
                        let left = matches!(err, ClientError::Closed);
                        answers.left.store(left, Ordering::SeqCst);
                        // Whoever waits for one learns that the device is gone.
                        *lock(&answers.pending) = None;
                        return;
                    }
                }
            }
        })?;
        Ok(Self(shared))
    }

    /// Whether the device's connection has ended, for whatever reason.
    pub fn is_gone(&self) -> bool {
        lock(&self.0.pending).is_none()
    }

    /// Whether the device has left its server's bus, asked after a request failed: that may be the
    /// first sign of it, so this waits a moment for the connection to end.
    pub fn has_left(&self) -> bool {
        let deadline = Instant::now() + LEAVE_GRACE;
        while !self.is_gone() && Instant::now() < deadline {
            thread::sleep(LEAVE_POLL);
        }
        self.0.left.load(Ordering::SeqCst)
    }

    /// Asks a bulk or interrupt IN endpoint for up to `length` bytes.
    pub fn read(&self, endpoint: u8, length: u32) -> Transfer {
        self.0.submit(endpoint | 0x80, length, Vec::new(), [0; 8])
    }

    /// Sends `data` to a bulk OUT endpoint, as one transfer.
    pub fn write(&self, endpoint: u8, data: Vec<u8>) -> Transfer {
        self.0.submit(endpoint & 0x7f, data.len() as u32, data, [0; 8])
    }

    /// A control request that returns data.
    pub fn control_in(&self, setup: Setup) -> Result<Vec<u8>, UsbError> {
        self.control(setup, Vec::new())
    }

    /// A control request with the data it sends, `setup.length` bytes.
    pub fn control_out(&self, setup: Setup, data: Vec<u8>) -> Result<(), UsbError> {
        self.control(setup, data).map(drop)
    }

    /// A control request in either direction, to wait for: `data` is what it sends.
    pub fn start_control(&self, setup: Setup, data: Vec<u8>) -> Transfer {
        let endpoint = if setup.is_in() { 0x80 } else { 0 };
        self.0.submit(endpoint, setup.length.into(), data, setup.to_wire())
    }

    fn control(&self, setup: Setup, data: Vec<u8>) -> Result<Vec<u8>, UsbError> {
        self.start_control(setup, data).wait(CONTROL_TIMEOUT)?.ok_or(UsbError::TimedOut)
    }

    fn descriptor(&self, value: u16, index: u16, length: u16) -> Result<Vec<u8>, UsbError> {
        self.control_in(Setup { request_type: 0x80, request: GET_DESCRIPTOR, value, index, length })
    }

    /// The byte at `at` of the device's descriptor.
    fn device_descriptor(&self, at: usize) -> Result<u8, UsbError> {
        let descriptor = self.descriptor(DESCRIPTOR_DEVICE, 0, 18)?;
        descriptor
            .get(at)
            .copied()
            .ok_or_else(|| UsbError::Descriptors("the device's is too short".into()))
    }

    /// The device's configurations, those that can be read.
    pub fn configurations(&self) -> Result<Vec<Configuration>, UsbError> {
        let malformed = |err: DescriptorError| UsbError::Descriptors(err.to_string());
        let count = self.device_descriptor(17)?;
        let mut configurations = Vec::new();
        for index in 0..u16::from(count) {
            let value = DESCRIPTOR_CONFIGURATION | index;
            let header = match self.descriptor(value, 0, 9) {
                // A device may hide a configuration that doesn't apply.
                Err(UsbError::Stalled) => continue,
                header => header?,
            };
            let length = configuration_total_length(&header).map_err(malformed)?;
            let descriptors = self.descriptor(value, 0, length)?;
            configurations.push(parse_configuration(&descriptors).map_err(malformed)?);
        }
        Ok(configurations)
    }

    pub fn serial_number(&self) -> Result<String, UsbError> {
        let index = self.device_descriptor(16)?;
        let raw = self.descriptor(DESCRIPTOR_STRING | u16::from(index), LANGUAGE_ENGLISH, 255)?;
        let text = raw.get(2..).unwrap_or_default();
        let units = text.as_chunks().0.iter().map(|unit| u16::from_le_bytes(*unit));
        Ok(char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect())
    }

    pub fn set_configuration(&self, value: u8) -> Result<(), UsbError> {
        let value = value.into();
        let setup =
            Setup { request_type: 0, request: SET_CONFIGURATION, value, index: 0, length: 0 };
        self.control_out(setup, Vec::new())
    }

    pub fn set_interface(&self, interface: u8, alternate: u8) -> Result<(), UsbError> {
        let setup = Setup {
            request_type: 1,
            request: SET_INTERFACE,
            value: alternate.into(),
            index: interface.into(),
            length: 0,
        };
        self.control_out(setup, Vec::new())
    }
}

impl Shared {
    /// Submits a request to `endpoint` (bit 7: IN). One that can't be sent completes at once,
    /// with an error.
    fn submit(&self, endpoint: u8, length: u32, data: Vec<u8>, setup: [u8; 8]) -> Transfer {
        let (completion, transfer) = mpsc::channel();
        let transfer = Transfer(transfer);
        let mut writer = lock(&self.writer);
        let (writer, sequence) = &mut *writer;
        let direction = if endpoint & 0x80 != 0 { Direction::In } else { Direction::Out };
        // The answer doesn't say its direction: bit 0 does (see `seqnum_is_in`).
        *sequence = (*sequence + 1) & (u32::MAX >> 1);
        let seqnum = *sequence << 1 | direction as u32;
        let command = CmdSubmit {
            seqnum,
            devid: self.device_id,
            direction,
            endpoint: endpoint & 0x0f,
            transfer_flags: 0,
            transfer_buffer_length: length,
            interval: 0,
            setup,
            data,
        };
        // Known before it is sent: the answer may be faster than us.
        match &mut *lock(&self.pending) {
            Some(pending) => pending.insert(seqnum, completion),
            None => return transfer,
        };
        let sent = encode_cmd_submit(&command)
            .map_err(io::Error::other)
            .and_then(|bytes| writer.write_all(&bytes));
        if let Err(err) = sent {
            log::debug!("usb: a request couldn't be sent: {err}");
            if let Some(pending) = &mut *lock(&self.pending) {
                pending.remove(&seqnum);
            }
        }
        transfer
    }

    fn complete(&self, reply: UsbIpReply) {
        let UsbIpReply::Submit { seqnum, status, data, .. } = reply else { return };
        let completion = lock(&self.pending).as_mut().and_then(|pending| pending.remove(&seqnum));
        let Some(completion) = completion else { return };
        // Nobody waiting for it any more is fine.
        let _ = completion.send(match status {
            0 => Ok(data),
            -32 => Err(UsbError::Stalled),
            -108 | -19 | -104 => Err(UsbError::Gone),
            status => Err(UsbError::Failed(status)),
        });
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
