//! Ethernet between the head unit's network and the iPhone's for CarPlay.

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use nac_link::Stop;

use crate::Reads;
use crate::host::{Transfer, UsbDevice, UsbError};
use crate::ncm::{BlockRules, NcmFunction, StatusEndpoint, unpack};

/// The frames under way to a device at once.
const FRAMES: usize = 64;
/// The frames that wait for room. The oldest are dropped, as by the time a device takes frames
/// (an iPhone's network opens late), only the newest are of use.
const WAITING_FRAMES: usize = 16;

/// A device's network function, running.
pub(crate) struct Network {
    device: UsbDevice,
    function: NcmFunction,
    rules: BlockRules,
    /// Why its notifications can't be read any more.
    status_ended: Arc<OnceLock<UsbError>>,
}

impl Network {
    /// Brings up `function` of `device`, whose configuration has to be set.
    pub fn start(device: &UsbDevice, function: NcmFunction) -> Result<Self, UsbError> {
        let rules = function.start(device)?;
        Ok(Self { device: device.clone(), function, rules, status_ended: Arc::default() })
    }

    /// Reads the device's notifications from now on until it is gone, as a host's driver does. An
    /// iPhone takes no frames before somebody reads them. [`carry`] fails once that has.
    pub fn follow_status(&self) -> io::Result<()> {
        let Some(status) = self.function.status else {
            log::warn!("iPhone: its network has no notifications to read");
            return Ok(());
        };
        let (device, ended) = (self.device.clone(), Arc::clone(&self.status_ended));
        let read = move || {
            let _ = ended.set(follow_status(&device, status));
        };
        thread::Builder::new().name("ncm-status".into()).spawn(read).map(drop)
    }

    /// The number of its control interface.
    pub fn control_interface(&self) -> u8 {
        self.function.control
    }
}

/// Reads the notifications and drops them. Returns why it can't go on.
fn follow_status(
    device: &UsbDevice,
    StatusEndpoint { address, packet }: StatusEndpoint,
) -> UsbError {
    let mut reads = Reads::new(device, address, packet.into());
    loop {
        if let Err(err) = reads.next() {
            return err;
        }
    }
}

/// Sends frames to a network.
struct Sender<'a> {
    network: &'a Network,
    under_way: VecDeque<Transfer>,
    waiting: VecDeque<Vec<u8>>,
    /// Whether the device has ever taken one.
    is_open: bool,
    sequence: u16,
}

impl<'a> Sender<'a> {
    fn new(network: &'a Network) -> Self {
        Self {
            network,
            under_way: VecDeque::new(),
            waiting: VecDeque::new(),
            is_open: false,
            sequence: 0,
        }
    }

    /// Clears away the transfers that are over, and sends what waits. Returns whether the device has
    /// taken one. If it refuses one, it takes no others either.
    fn settle(&mut self) -> Result<bool, UsbError> {
        let mut has_taken = false;
        while let Some(oldest) = self.under_way.front() {
            match oldest.wait(Duration::ZERO) {
                Ok(None) => break,
                Ok(Some(_)) => has_taken = true,
                // Its reader finds that out, and is the one to tell which device it is.
                Err(UsbError::Gone) => {}
                Err(err) => return Err(err),
            }
            self.under_way.pop_front();
        }
        self.is_open |= has_taken;
        self.send_waiting();
        Ok(has_taken)
    }

    /// Sends `frame` as soon as there is room for it, unless newer ones take its place.
    fn send(&mut self, frame: &[u8]) {
        if self.waiting.len() == WAITING_FRAMES {
            self.waiting.pop_front();
        }
        self.waiting.push_back(frame.to_vec());
        self.send_waiting();
    }

    fn send_waiting(&mut self) {
        let Network { device, function, rules, .. } = self.network;
        // What is under way can't be taken back, so a closed network gets one frame to find out when
        // it opens.
        let room = if self.is_open { FRAMES } else { 1 };
        while self.under_way.len() < room
            && let Some(frame) = self.waiting.pop_front()
        {
            if let Some(block) = rules.pack(&frame, self.sequence) {
                self.sequence = self.sequence.wrapping_add(1);
                self.under_way.push_back(device.write(function.bulk.endpoint_out, block));
            }
        }
    }
}

/// Carries the frames that come from a network to the other one until `stop` is set.
/// Each is shown to `watch` first; `taken` is called when the other one has taken some.
pub(crate) fn carry(
    from: &Network,
    to: &Network,
    stop: &Stop,
    watch: impl Fn(&[u8]),
    taken: impl Fn(),
) -> Result<(), UsbError> {
    let mut reads = Reads::new(&from.device, from.function.bulk.endpoint_in, from.rules.max_in);
    let mut sender = Sender::new(to);
    while !stop.is_stopped() {
        let block = reads.next()?;
        if let Some(err) = from.status_ended.get() {
            return Err(err.clone());
        }
        if sender.settle()? {
            taken();
        }
        let Some(block) = block else { continue };
        let frames = unpack(&block).unwrap_or_else(|err| {
            // A read that ended with nothing in it is no block at all.
            if !block.is_empty() {
                log::warn!("iPhone: {err} of {} bytes", block.len());
            }
            Vec::new()
        });
        for frame in frames {
            watch(frame);
            sender.send(frame);
        }
    }
    Ok(())
}
