//! The car around a running machine, as far as the host emulates it beyond the vehicle
//! controller: where it is, and what its radio receives there.
//!
//! [`Car`] is the one owner of the car's place: it tells the GNSS receiver (the position link,
//! [`nac_gnss::host`]) and the radio's surroundings ([`nac_broadcast::host`]) the same place.
//! Both run while the machine does and end with it.

use std::net::SocketAddr;

use nac_broadcast::host::{Broadcast, Settings as BroadcastSettings};
use nac_gnss::host::PositionLink;

use crate::settings::Place;

/// What a machine's car is started with.
#[derive(Clone, Debug)]
pub struct CarSettings {
    /// Where it is parked.
    pub place: Place,
    /// What is on air around it; `None`: the radio receives the chip's built-in test stations.
    pub broadcast: Option<BroadcastSettings>,
}

/// A running machine's car.
pub struct Car {
    _position: PositionLink,
    _broadcast: Option<Broadcast>,
}

/// The machine's ends of the car's links.
#[derive(Clone, Copy, Debug)]
pub struct CarLinks {
    pub position: SocketAddr,
    pub radio: SocketAddr,
}

impl Car {
    pub fn start(settings: &CarSettings, links: CarLinks) -> Self {
        let position = PositionLink::spawn(links.position, settings.place.parked());
        let broadcast = settings
            .broadcast
            .clone()
            .map(|broadcast| Broadcast::start(broadcast, settings.place.position(), links.radio));
        Car { _position: position, _broadcast: broadcast }
    }
}
