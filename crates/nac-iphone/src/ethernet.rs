//! Ethernet between the head unit's network and the iPhone's.
//!
//! In its CarPlay mode the iPhone has two network functions, the unit's gadget one. The iPhone
//! doesn't say which of its two CarPlay uses, so the bridge follows both, as an Ethernet switch
//! does: it remembers on which network a sender of the iPhone's is and sends the unit's frames for
//! it there. Frames for a group or for somebody unknown go to both.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use nac_link::Stop;

use crate::Reads;
use crate::host::{Transfer, UsbDevice, UsbError, lock};
use crate::ncm::{BlockRules, NcmFunction, unpack};

/// The frames under way to a device at once. While it takes none (an iPhone before CarPlay
/// starts), further ones are dropped, as a network does.
const FRAMES: usize = 64;
/// How many senders are remembered. Frames for further ones go to both networks.
const MAX_SENDERS: usize = 256;

type Address = [u8; 6];

/// A device's network function, running.
pub(crate) struct Network {
    device: UsbDevice,
    function: NcmFunction,
    rules: BlockRules,
}

impl Network {
    /// Brings up `function` of `device`, whose configuration has to be set.
    pub fn start(device: &UsbDevice, function: NcmFunction) -> Result<Self, UsbError> {
        let rules = function.start(device)?;
        Ok(Self { device: device.clone(), function, rules })
    }

    /// Passes the frames that come from it, the `owner`'s, to `take` until `stop` is set.
    fn receive(
        &self,
        owner: &str,
        stop: &Stop,
        mut take: impl FnMut(&[u8]),
    ) -> Result<(), UsbError> {
        let endpoint = self.function.bulk.endpoint_in;
        let mut reads = Reads::new(&self.device, endpoint, self.rules.max_in);
        let mut has_sent = false;
        while !stop.is_stopped() {
            let Some(block) = reads.next()? else { continue };
            let frames = unpack(&block).unwrap_or_else(|err| {
                // A read that ended with nothing in it is no block at all.
                if !block.is_empty() {
                    log::warn!("iPhone: {err} of {} bytes", block.len());
                }
                Vec::new()
            });
            if !frames.is_empty() && !std::mem::replace(&mut has_sent, true) {
                let interfaces = self.function;
                log::info!("iPhone: the {owner}'s network {interfaces} carries data");
            }
            frames.into_iter().for_each(&mut take);
        }
        Ok(())
    }
}

/// Sends frames to a network.
struct Sender<'a> {
    network: &'a Network,
    under_way: VecDeque<Transfer>,
    sequence: u16,
}

impl<'a> Sender<'a> {
    fn new(network: &'a Network) -> Self {
        Self { network, under_way: VecDeque::new(), sequence: 0 }
    }

    /// Sends `frame`, or drops it if the device doesn't take any.
    fn send(&mut self, frame: &[u8]) {
        while self.under_way.front().is_some_and(|oldest| !oldest.is_pending()) {
            self.under_way.pop_front();
        }
        if self.under_way.len() >= FRAMES {
            return;
        }
        let Network { device, function, rules } = self.network;
        if let Some(block) = rules.pack(frame, self.sequence) {
            self.sequence = self.sequence.wrapping_add(1);
            self.under_way.push_back(device.write(function.bulk.endpoint_out, block));
        }
    }
}

/// On which of the iPhone's networks its senders are, by their Ethernet addresses.
#[derive(Default)]
struct Senders(HashMap<Address, usize>);

impl Senders {
    /// Remembers that `frame` came from `network`.
    fn learn(&mut self, frame: &[u8], network: usize) {
        let Some(source) = address(frame, 6) else { return };
        // A group sends nothing.
        let is_group = source[0] & 1 != 0;
        if !is_group && (self.0.len() < MAX_SENDERS || self.0.contains_key(&source)) {
            self.0.insert(source, network);
        }
    }

    /// The network of the one `frame` is for; `None` if that is a group or unknown.
    fn network_for(&self, frame: &[u8]) -> Option<usize> {
        self.0.get(&address(frame, 0)?).copied()
    }
}

fn address(frame: &[u8], at: usize) -> Option<Address> {
    frame.get(at..at + 6)?.try_into().ok()
}

/// The unit's network and the iPhone's, connected.
pub(crate) struct Ethernet<'a> {
    unit: &'a Network,
    phone: &'a [Network],
    senders: Mutex<Senders>,
    /// Shared by the iPhone's networks, as the unit's blocks are numbered.
    to_unit: Mutex<Sender<'a>>,
}

impl<'a> Ethernet<'a> {
    pub fn new(unit: &'a Network, phone: &'a [Network]) -> Self {
        Self { unit, phone, senders: Mutex::default(), to_unit: Mutex::new(Sender::new(unit)) }
    }

    /// Carries the unit's frames to the iPhone until `stop` is set.
    pub fn carry_to_phone(&self, stop: &Stop) -> Result<(), UsbError> {
        let mut networks: Vec<_> = self.phone.iter().map(Sender::new).collect();
        self.unit.receive("head unit", stop, |frame| {
            let network = lock(&self.senders).network_for(frame);
            match network {
                Some(network) => networks[network].send(frame),
                None => networks.iter_mut().for_each(|network| network.send(frame)),
            }
        })
    }

    /// Carries the frames of the iPhone's `network`, by its place, to the unit until `stop` is set.
    pub fn carry_to_unit(&self, network: usize, stop: &Stop) -> Result<(), UsbError> {
        self.phone[network].receive("iPhone", stop, |frame| {
            lock(&self.senders).learn(frame, network);
            lock(&self.to_unit).send(frame);
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNIT: Address = [2, 0, 0, 0, 0, 0x10];

    fn frame(to: Address, from: Address) -> Vec<u8> {
        [to, from].concat()
    }

    #[test]
    fn a_frame_goes_to_the_network_its_receiver_was_last_seen_on() {
        let mut senders = Senders::default();
        let (one, other) = ([2, 0, 0, 0, 0, 1], [2, 0, 0, 0, 0, 2]);
        senders.learn(&frame(UNIT, one), 0);
        senders.learn(&frame(UNIT, other), 1);
        assert_eq!(senders.network_for(&frame(one, UNIT)), Some(0));
        assert_eq!(senders.network_for(&frame(other, UNIT)), Some(1));
        senders.learn(&frame(UNIT, one), 1);
        assert_eq!(senders.network_for(&frame(one, UNIT)), Some(1));
    }

    #[test]
    fn a_group_and_a_stranger_are_on_no_network() {
        let mut senders = Senders::default();
        let group = [0x33, 0x33, 0, 0, 0, 1];
        senders.learn(&frame(UNIT, group), 1);
        assert_eq!(senders.network_for(&frame(group, UNIT)), None);
        assert_eq!(senders.network_for(&frame([2, 0, 0, 0, 0, 3], UNIT)), None);
        senders.learn(&[0; 11], 1);
        assert_eq!(senders.network_for(&[0; 5]), None);
    }

    #[test]
    fn only_so_many_senders_are_remembered() {
        let mut senders = Senders::default();
        let sender = |number: usize| [2, 0, 0, 0, (number >> 8) as u8, number as u8];
        for number in 0..=MAX_SENDERS {
            senders.learn(&frame(UNIT, sender(number)), 1);
        }
        assert_eq!(senders.network_for(&frame(sender(MAX_SENDERS), UNIT)), None);
        // One that is known can still move.
        senders.learn(&frame(UNIT, sender(0)), 0);
        assert_eq!(senders.network_for(&frame(sender(0), UNIT)), Some(0));
    }
}
