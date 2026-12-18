//! The chip as its Hydra driver presents it through `/dev/ptap`: services found on the chip,
//! announced to the program that registers a driver for their class, and their queues.
//!
//! The CSR9300 is a *Hydra* chip: subsystems (the curator that manages the chip, Wi-Fi,
//! Bluetooth, audio) each run their own firmware and offer *services* to the host. The
//! firmware's Bluetooth service registers a driver for the Bluetooth class, enables the service
//! it is given, creates one queue pair on it and runs BCSP through it: its BCSP bytes go into
//! buffers towards the chip, and it keeps fifty empty buffers queued for the chip's bytes.
//!
//! [`Hydra`] is that, for the Bluetooth subsystem; each open of the device is a [`Client`]
//! (the daemon's open handle). It does no I/O: every call returns the messages for the
//! clients.

use std::collections::VecDeque;
use std::time::Instant;

use crate::bluetooth::{Bluetooth, Notice};
use crate::ptap::{Direction, Message, Request, status};

/// The class of the Bluetooth service, as the firmware's driver registers it.
pub const BLUETOOTH_CLASS: u16 = 0x0100;
/// The Bluetooth service's id: the number of its subsystem.
pub const BLUETOOTH_SERVICE: u16 = 2;

/// An open handle of `/dev/ptap`.
pub type Client = u32;

/// A message for a client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delivery {
    pub client: Client,
    pub message: Message,
}

/// The chip's services and who drives them.
#[derive(Debug)]
pub struct Hydra {
    bluetooth: Bluetooth,
    /// The client driving the Bluetooth service.
    owner: Option<Owner>,
}

#[derive(Debug)]
struct Owner {
    client: Client,
    /// The queue pair's connection id, once created.
    queue: Option<u16>,
    /// Empty buffers from the host: token and size, oldest first.
    buffers: VecDeque<(u16, usize)>,
    /// The chip's bytes waiting for a buffer.
    pending: VecDeque<u8>,
}

/// What a call did, for the daemon to send and log.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub deliveries: Vec<Delivery>,
    pub notices: Vec<Notice>,
}

impl Hydra {
    pub fn new(bluetooth: Bluetooth) -> Self {
        Self { bluetooth, owner: None }
    }

    pub fn bluetooth(&self) -> &Bluetooth {
        &self.bluetooth
    }

    /// Handles a client's request.
    pub fn request(&mut self, client: Client, request: &Request, now: Instant) -> Outcome {
        let mut outcome = Outcome::default();
        let respond = |token: u16, status: u8| Delivery {
            client,
            message: Message::Response { request: request.code(), token, status },
        };
        match *request {
            Request::RegisterDriver { token, class } => {
                outcome.deliveries.push(respond(token, status::OK));
                if class == BLUETOOTH_CLASS && self.owner.is_none() {
                    self.owner = Some(Owner {
                        client,
                        queue: None,
                        buffers: VecDeque::new(),
                        pending: VecDeque::new(),
                    });
                    let entered = Message::ServiceEntered { service: BLUETOOTH_SERVICE };
                    outcome.deliveries.push(Delivery { client, message: entered });
                }
            }
            Request::UnregisterDriver { token, class } => {
                if class == BLUETOOTH_CLASS && self.owns(client) {
                    self.release(client);
                }
                outcome.deliveries.push(respond(token, status::OK));
            }
            Request::Close => {
                outcome.deliveries.push(Delivery { client, message: Message::Closed })
            }
            Request::Enable { token, service, .. } => {
                let status =
                    self.with_service(client, service, |hydra| hydra.bluetooth.power_on(now));
                outcome.deliveries.push(respond(token, status));
                self.flush(&mut outcome);
            }
            Request::Disable { token, service } => {
                let status =
                    self.with_service(client, service, |hydra| hydra.bluetooth.power_off());
                outcome.deliveries.push(respond(token, status));
            }
            Request::CreateQueuePair { token, service, connection } => {
                let status = self.with_service(client, service, |hydra| {
                    if let Some(owner) = &mut hydra.owner {
                        owner.queue = Some(connection);
                    }
                });
                outcome.deliveries.push(respond(token, status));
            }
            Request::DestroyQueuePair { service, connection } => {
                self.with_service(client, service, |hydra| {
                    if let Some(owner) =
                        hydra.owner.as_mut().filter(|owner| owner.queue == Some(connection))
                    {
                        owner.queue = None;
                        owner.buffers.clear();
                    }
                });
            }
            Request::Enqueue { service, direction, token, connection, data } => {
                let queued = self.owner.as_ref().is_some_and(|owner| {
                    owner.client == client
                        && service == BLUETOOTH_SERVICE
                        && owner.queue == Some(connection)
                });
                if !queued {
                    let message = Message::Completed {
                        direction,
                        token,
                        status: status::NO_SERVICE,
                        data: Vec::new(),
                    };
                    outcome.deliveries.push(Delivery { client, message });
                    return outcome;
                }
                match direction {
                    Direction::ToChip => {
                        outcome.notices.extend(self.bluetooth.receive(data, now));
                        let message = Message::Completed {
                            direction,
                            token,
                            status: status::OK,
                            data: Vec::new(),
                        };
                        outcome.deliveries.push(Delivery { client, message });
                    }
                    Direction::FromChip => {
                        if let Some(owner) = &mut self.owner {
                            owner.buffers.push_back((token, data.len()));
                        }
                    }
                }
                self.flush(&mut outcome);
            }
        }
        outcome
    }

    /// A client closed the device: whatever it drove is released, as when it exits.
    pub fn closed(&mut self, client: Client) {
        if self.owns(client) {
            self.release(client);
        }
    }

    /// When [`timer`](Self::timer) wants to run next.
    pub fn deadline(&self) -> Option<Instant> {
        self.bluetooth.deadline()
    }

    pub fn timer(&mut self, now: Instant) -> Outcome {
        self.bluetooth.timer(now);
        let mut outcome = Outcome::default();
        self.flush(&mut outcome);
        outcome
    }

    fn owns(&self, client: Client) -> bool {
        self.owner.as_ref().is_some_and(|owner| owner.client == client)
    }

    fn release(&mut self, client: Client) {
        debug_assert!(self.owns(client));
        self.owner = None;
        self.bluetooth.power_off();
    }

    /// Runs `action` if `service` is the client's; returns the response status.
    fn with_service(&mut self, client: Client, service: u16, action: impl FnOnce(&mut Self)) -> u8 {
        if service == BLUETOOTH_SERVICE && self.owns(client) {
            action(self);
            status::OK
        } else {
            status::NO_SERVICE
        }
    }

    /// Moves the chip's output into the host's empty buffers.
    fn flush(&mut self, outcome: &mut Outcome) {
        let output = self.bluetooth.take_output();
        let Some(owner) = &mut self.owner else { return };
        owner.pending.extend(output);
        while !owner.pending.is_empty() {
            let Some((token, size)) = owner.buffers.pop_front() else { break };
            let take = size.min(owner.pending.len());
            let data: Vec<u8> = owner.pending.drain(..take).collect();
            let message = Message::Completed {
                direction: Direction::FromChip,
                token,
                status: status::OK,
                data,
            };
            outcome.deliveries.push(Delivery { client: owner.client, message });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bluetooth::tests::bluetooth;

    const DRIVER: Client = 1;

    fn messages(outcome: &Outcome) -> Vec<Message> {
        outcome.deliveries.iter().map(|delivery| delivery.message.clone()).collect()
    }

    /// The firmware's Bluetooth service, up to its queue pair with `buffers` empty buffers.
    fn started(buffers: u16) -> (Hydra, Instant) {
        let now = Instant::now();
        let mut hydra = Hydra::new(bluetooth());
        let registered = hydra.request(
            DRIVER,
            &Request::RegisterDriver { token: 0, class: BLUETOOTH_CLASS },
            now,
        );
        assert_eq!(
            messages(&registered),
            [
                Message::Response { request: 1, token: 0, status: 0 },
                Message::ServiceEntered { service: BLUETOOTH_SERVICE }
            ]
        );
        let enabled = hydra.request(
            DRIVER,
            &Request::Enable { token: 1, service: BLUETOOTH_SERVICE, unmapped: false },
            now,
        );
        assert_eq!(messages(&enabled), [Message::Response { request: 12, token: 1, status: 0 }]);
        let pair =
            Request::CreateQueuePair { token: 2, service: BLUETOOTH_SERVICE, connection: 0x1000 };
        assert_eq!(
            messages(&hydra.request(DRIVER, &pair, now)),
            [Message::Response { request: 7, token: 2, status: 0 }]
        );
        for token in 0..buffers {
            let buffer = Request::Enqueue {
                service: BLUETOOTH_SERVICE,
                direction: Direction::FromChip,
                token: 100 + token,
                connection: 0x1000,
                data: &[0; 256],
            };
            hydra.request(DRIVER, &buffer, now);
        }
        (hydra, now)
    }

    #[test]
    fn the_chip_syncs_into_the_first_empty_buffer() {
        let (mut hydra, now) = started(0);
        let buffer = Request::Enqueue {
            service: BLUETOOTH_SERVICE,
            direction: Direction::FromChip,
            token: 9,
            connection: 0x1000,
            data: &[0; 256],
        };
        let filled = hydra.request(DRIVER, &buffer, now);
        let [Message::Completed { direction: Direction::FromChip, token: 9, status: 0, data }] =
            &messages(&filled)[..]
        else {
            panic!("{filled:?}")
        };
        assert_eq!(
            (data.first(), data.last()),
            (Some(&0xC0), Some(&0xC0)),
            "a SLIP frame: the SYNC"
        );
    }

    #[test]
    fn data_towards_the_chip_is_completed() {
        let (mut hydra, now) = started(50);
        let send = Request::Enqueue {
            service: BLUETOOTH_SERVICE,
            direction: Direction::ToChip,
            token: 3,
            connection: 0x1000,
            data: &[0xC0, 0xC0],
        };
        let outcome = hydra.request(DRIVER, &send, now);
        assert!(messages(&outcome).contains(&Message::Completed {
            direction: Direction::ToChip,
            token: 3,
            status: 0,
            data: Vec::new()
        }));
    }

    #[test]
    fn other_classes_get_no_service_and_strangers_no_queue() {
        let (mut hydra, now) = started(0);
        let other = hydra.request(7, &Request::RegisterDriver { token: 0, class: 0x0200 }, now);
        assert_eq!(messages(&other), [Message::Response { request: 1, token: 0, status: 0 }]);
        let enable = hydra.request(
            7,
            &Request::Enable { token: 1, service: BLUETOOTH_SERVICE, unmapped: false },
            now,
        );
        assert_eq!(
            messages(&enable),
            [Message::Response { request: 12, token: 1, status: status::NO_SERVICE }]
        );
    }

    #[test]
    fn closing_releases_the_service_for_the_next_start() {
        let (mut hydra, now) = started(1);
        assert!(hydra.bluetooth().is_powered());
        hydra.closed(DRIVER);
        assert!(!hydra.bluetooth().is_powered());
        let again =
            hydra.request(2, &Request::RegisterDriver { token: 0, class: BLUETOOTH_CLASS }, now);
        assert_eq!(messages(&again)[1], Message::ServiceEntered { service: BLUETOOTH_SERVICE });
    }
}
