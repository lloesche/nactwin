//! The car around a running machine, as far as the host emulates it beyond the vehicle
//! controller: where it is, and what its radio receives there.
//!
//! [`Car`] is the one owner of the car's place: it tells the GNSS receiver (the position link,
//! [`nac_gnss::host`]) and the radio's surroundings ([`nac_broadcast::host`]) the same place.
//! Both run while the machine does and end with it.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use nac_broadcast::audio::Output;
use nac_broadcast::host::{Broadcast, Settings as BroadcastSettings, Sound};
use nac_broadcast::transmitter::Catalogue;
use nac_gnss::host::PositionLink;

use crate::settings::{Place, RadioSound};

/// The transmitter catalogue and stream-cache path shared across boots in a run.
#[derive(Clone, Debug)]
pub struct BroadcastSource {
    pub catalogue: Arc<Catalogue>,
    pub streams: PathBuf,
}

impl BroadcastSource {
    /// Builds the radio's broadcast settings for `radio_sound`.
    pub fn settings(&self, radio_sound: &RadioSound) -> BroadcastSettings {
        let output = match radio_sound {
            RadioSound::Speakers => Some(Output::Speakers),
            RadioSound::Off => None,
            RadioSound::Record(file) => Some(Output::Record(file.clone())),
        };
        let sound = output.map(|output| Sound { output, streams: self.streams.clone() });
        BroadcastSettings { catalogue: Arc::clone(&self.catalogue), sound }
    }
}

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
