//! The car around a running machine, as far as the host emulates it beyond the vehicle
//! controller: where it is, and what its radio receives there.
//!
//! [`Car`] is the one owner of the car's place: it tells the GNSS receiver (the position link,
//! [`nac_gnss::host`]) and the radio's surroundings ([`nac_broadcast::host`]) the same place.
//! Both run while the machine does and end with it.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use nac_broadcast::audio::Output;
use nac_broadcast::bundled;
use nac_broadcast::host::{Broadcast, Settings as BroadcastSettings, Sound};
use nac_broadcast::transmitter::Catalogue;
use nac_gnss::host::PositionLink;

use crate::settings::{EffectiveSettings, Place, RadioSound};

/// Optional local transmitter catalogue override in the data folder (`nac-broadcast import`
/// makes it).
const CATALOGUE: &str = "broadcast/transmitters.tsv";
/// Local cache for live stream lookups, layered over the bundled stream table.
const STREAMS: &str = "broadcast/streams.tsv";

/// The transmitter catalogue and stream-cache path shared across boots in a run.
#[derive(Clone, Debug)]
pub struct BroadcastSource {
    pub catalogue: Arc<Catalogue>,
    pub streams: PathBuf,
}

impl BroadcastSource {
    /// Loads the transmitter catalogue for the car's radio: a local override in `data_dir` if
    /// present, otherwise the bundled catalogue. When a local override exists but cannot be used,
    /// falls back to the bundled catalogue and returns a single user-facing notice.
    pub fn load(data_dir: &Path) -> (Self, Option<String>) {
        let path = data_dir.join(CATALOGUE);
        let streams = data_dir.join(STREAMS);
        let (catalogue, notice) = match load_local_catalogue(&path) {
            Ok(Some(catalogue)) => {
                log::info!(
                    "{} transmitters loaded from {}",
                    catalogue.transmitters().len(),
                    path.display()
                );
                (catalogue, None)
            }
            Ok(None) => {
                let catalogue = bundled::catalogue();
                log::info!("{} transmitters known (bundled)", catalogue.transmitters().len());
                (catalogue, None)
            }
            Err(err) => {
                let notice = format!(
                    "Could not read transmitter catalogue {}: {err}. Using the bundled catalogue.",
                    path.display()
                );
                log::warn!("{notice}");
                (bundled::catalogue(), Some(notice))
            }
        };
        (BroadcastSource { catalogue: Arc::new(catalogue), streams }, notice)
    }

    /// Builds the radio's broadcast settings for a machine started with `settings`.
    pub fn settings(&self, settings: &EffectiveSettings) -> BroadcastSettings {
        let output = match &settings.radio_sound {
            RadioSound::Speakers => Some(Output::Speakers),
            RadioSound::Off => None,
            RadioSound::Record(file) => Some(Output::Record(file.clone())),
        };
        let sound = output.map(|output| Sound { output, streams: Some(self.streams.clone()) });
        BroadcastSettings {
            catalogue: Arc::clone(&self.catalogue),
            sound,
            traffic: settings.road_traffic,
        }
    }
}

fn load_local_catalogue(path: &Path) -> Result<Option<Catalogue>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Catalogue::parse(&text).map(Some).map_err(|err| err.to_string()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.to_string()),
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
    /// The place used by the running GNSS receiver and the outside sensor.
    pub place: Place,
    _position: PositionLink,
    broadcast: Option<Broadcast>,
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
        Car { place: settings.place, _position: position, broadcast }
    }

    /// Puts simulated traffic on the roads, or clears them.
    pub fn set_road_traffic(&self, on: bool) {
        if let Some(broadcast) = &self.broadcast {
            broadcast.set_traffic(on);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nactwin-car-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_local_catalogue_uses_bundled_without_notice() {
        let dir = temp_dir("bundled");
        let (source, notice) = BroadcastSource::load(&dir);
        assert_eq!(notice, None);
        assert!(source.catalogue.transmitters().len() > 1000);
        assert_eq!(source.streams, dir.join(STREAMS));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn local_catalogue_overrides_bundled_catalogue() {
        let dir = temp_dir("override");
        let catalogue_path = dir.join(CATALOGUE);
        std::fs::create_dir_all(catalogue_path.parent().unwrap()).unwrap();
        std::fs::write(
            &catalogue_path,
            "90300\t53.519228\t10.102836\t280\t80\tH\tND\tD451\tNDR 90,3\tNDR 90,3\tCustom\n",
        )
        .unwrap();
        let (source, notice) = BroadcastSource::load(&dir);
        assert_eq!(notice, None);
        assert_eq!(source.catalogue.transmitters().len(), 1);
        assert_eq!(source.catalogue.transmitters()[0].site, "Custom");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unreadable_local_catalogue_falls_back_to_bundled_with_one_notice() {
        let dir = temp_dir("corrupt");
        let catalogue_path = dir.join(CATALOGUE);
        std::fs::create_dir_all(catalogue_path.parent().unwrap()).unwrap();
        std::fs::write(&catalogue_path, "not\ta\tvalid\tline\n").unwrap();
        let (source, notice) = BroadcastSource::load(&dir);
        assert!(source.catalogue.transmitters().len() > 1000);
        let notice = notice.expect("corrupt override should report a notice");
        assert!(notice.contains("Using the bundled catalogue"), "{notice}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
