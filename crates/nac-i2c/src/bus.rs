//! A bus of emulated devices, answering the firmware's transfers.

use std::collections::{BTreeMap, BTreeSet};

use crate::record::{Answer, Message, Transfer};

/// The device didn't acknowledge (`ENXIO` for the firmware).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Nack;

/// `ENXIO`, which Linux's I2C drivers report for an address nothing acknowledges.
const ENXIO: u32 = 6;

/// A device on the bus. Each message of a transfer reaches it on its own, in order; a transfer
/// that ends is a stop condition ([`Device::stop`]), a message that follows another in the same
/// transfer a repeated start.
pub trait Device {
    /// The bytes the firmware writes in one message.
    fn write(&mut self, data: &[u8]) -> Result<(), Nack>;
    /// Fills `buf` with the bytes the firmware reads in one message.
    fn read(&mut self, buf: &mut [u8]) -> Result<(), Nack>;
    /// The transfer is over.
    fn stop(&mut self) {}
}

/// The devices on one bus, by address.
#[derive(Default)]
pub struct Bus {
    devices: BTreeMap<u16, Box<dyn Device>>,
}

impl Bus {
    pub fn new() -> Self {
        Self::default()
    }

    /// Puts `device` on the bus at `addr`, in place of one that was there.
    pub fn attach(&mut self, addr: u16, device: Box<dyn Device>) {
        self.devices.insert(addr, device);
    }

    /// Answers a transfer: every message goes to its device; the first one that isn't
    /// acknowledged fails the transfer, as a NACK ends it on the wire. Each device the transfer
    /// reached then sees its stop.
    pub fn transfer(&mut self, transfer: &Transfer) -> Answer {
        let seq = transfer.seq;
        let mut read = Vec::new();
        let mut reached = BTreeSet::new();
        let result = transfer.messages.iter().try_for_each(|message| {
            let addr = message.addr();
            let device = self.devices.get_mut(&addr).ok_or(Nack)?;
            reached.insert(addr);
            match message {
                Message::Write { data, .. } => device.write(data),
                Message::Read { len, .. } => {
                    let start = read.len();
                    read.resize(start + len, 0);
                    device.read(&mut read[start..])
                }
            }
        });
        for addr in reached {
            if let Some(device) = self.devices.get_mut(&addr) {
                device.stop();
            }
        }
        match result {
            Ok(()) => Answer::Done { seq, read },
            Err(Nack) => Answer::Failed { seq, errno: ENXIO },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    /// Records what reaches it; reads count up from its last written byte.
    #[derive(Default)]
    struct Probe {
        log: Rc<RefCell<Vec<String>>>,
        last: u8,
    }

    impl Device for Probe {
        fn write(&mut self, data: &[u8]) -> Result<(), Nack> {
            self.log.borrow_mut().push(format!("write {data:?}"));
            self.last = *data.last().ok_or(Nack)?;
            Ok(())
        }

        fn read(&mut self, buf: &mut [u8]) -> Result<(), Nack> {
            for (i, byte) in buf.iter_mut().enumerate() {
                *byte = self.last.wrapping_add(i as u8 + 1);
            }
            self.log.borrow_mut().push(format!("read {}", buf.len()));
            Ok(())
        }

        fn stop(&mut self) {
            self.log.borrow_mut().push("stop".into());
        }
    }

    fn write(addr: u16, data: &[u8]) -> Message {
        Message::Write { addr, data: data.to_vec() }
    }

    fn read(addr: u16, len: usize) -> Message {
        Message::Read { addr, len }
    }

    fn probed_bus() -> (Bus, Rc<RefCell<Vec<String>>>) {
        let log = Rc::default();
        let mut bus = Bus::new();
        bus.attach(0x1c, Box::new(Probe { log: Rc::clone(&log), last: 0 }));
        (bus, log)
    }

    #[test]
    fn messages_reach_their_device_and_reads_are_answered() {
        let (mut bus, log) = probed_bus();
        let transfer = Transfer { seq: 3, messages: vec![write(0x1c, &[9, 10]), read(0x1c, 3)] };
        assert_eq!(bus.transfer(&transfer), Answer::Done { seq: 3, read: vec![11, 12, 13] });
        assert_eq!(*log.borrow(), ["write [9, 10]", "read 3", "stop"]);
    }

    #[test]
    fn an_address_nobody_has_is_not_acknowledged() {
        let (mut bus, log) = probed_bus();
        let transfer = Transfer { seq: 4, messages: vec![write(0x1c, &[1]), read(0x50, 1)] };
        assert_eq!(bus.transfer(&transfer), Answer::Failed { seq: 4, errno: ENXIO });
        // The device saw its message and the stop that ended the transfer.
        assert_eq!(*log.borrow(), ["write [1]", "stop"]);
    }

    #[test]
    fn a_device_that_refuses_ends_the_transfer() {
        let (mut bus, log) = probed_bus();
        let transfer = Transfer { seq: 5, messages: vec![write(0x1c, &[]), read(0x1c, 1)] };
        assert_eq!(bus.transfer(&transfer), Answer::Failed { seq: 5, errno: ENXIO });
        assert_eq!(*log.borrow(), ["write []", "stop"]);
    }
}
