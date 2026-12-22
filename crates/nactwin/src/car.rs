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
use nac_broadcast::geo::Position;
use nac_broadcast::host::{Broadcast, Settings as BroadcastSettings, Sound};
use nac_broadcast::transmitter::Catalogue;
use nac_gnss::fix::Fix;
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

/// Minimum movement before recalculating FM/AM reception across the transmitter catalogue.
const BROADCAST_STEP_KM: f64 = 0.25;

/// A running machine's car.
pub struct Car {
    /// The starting place used by the outside-temperature weather poller for this boot.
    pub place: Place,
    position: PositionLink,
    broadcast: Option<Broadcast>,
    last_fix: Fix,
    last_sky_open: bool,
    last_broadcast: Position,
}

/// The machine's ends of the car's links.
#[derive(Clone, Copy, Debug)]
pub struct CarLinks {
    pub position: SocketAddr,
    pub radio: SocketAddr,
}

impl Car {
    pub fn start(settings: &CarSettings, links: CarLinks) -> Self {
        let parked = settings.place.parked();
        let start_pos = settings.place.position();
        let position = PositionLink::spawn(links.position, parked);
        let broadcast = settings
            .broadcast
            .clone()
            .map(|broadcast| Broadcast::start(broadcast, start_pos, links.radio));
        Car {
            place: settings.place,
            position,
            broadcast,
            last_fix: parked,
            last_sky_open: true,
            last_broadcast: start_pos,
        }
    }

    /// Moves the GNSS receiver to `fix` with `sky_open` (`false` inside tunnels so GNSS drops its
    /// fix while the inertial sensors keep feeling live motion), deduplicating identical updates
    /// and refreshing the radio's surroundings once the car has travelled far enough.
    pub fn move_to(&mut self, fix: Fix, sky_open: bool) {
        if self.last_fix == fix && self.last_sky_open == sky_open {
            return;
        }
        self.last_fix = fix;
        self.last_sky_open = sky_open;
        self.position.move_to(fix, sky_open);
        let pos = Position::new(fix.latitude, fix.longitude);
        if let Some(broadcast) = &self.broadcast
            && self.last_broadcast.distance_km(&pos) >= BROADCAST_STEP_KM
        {
            self.last_broadcast = pos;
            broadcast.move_to(pos);
        }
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

    #[test]
    fn moving_car_updates_position_link_and_throttles_broadcast_by_distance() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::time::Duration;

        let pos_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let radio_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let start = Place::DEFAULT;
        let catalogue = Catalogue::parse(
            "90300\t53.553100\t9.992500\t100\t80\tH\tND\tD451\tNDR 90,3\tNDR 90,3\tHamburg\n\
             91300\t48.135100\t11.582000\t100\t80\tH\tND\tD311\tBAYERN 1\tBAYERN 1\tMunich\n",
        )
        .unwrap();
        let settings = CarSettings {
            place: start,
            broadcast: Some(BroadcastSettings {
                catalogue: Arc::new(catalogue),
                sound: None,
                traffic: false,
            }),
        };
        let mut car = Car::start(
            &settings,
            CarLinks {
                position: pos_listener.local_addr().unwrap(),
                radio: radio_listener.local_addr().unwrap(),
            },
        );
        let (mut pos_guest, _) = pos_listener.accept().unwrap();
        pos_guest.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut pos_lines = BufReader::new(pos_guest.try_clone().unwrap()).lines();
        assert_eq!(pos_lines.next().unwrap().unwrap(), "hello 1");
        pos_guest.write_all(b"hello 1\n").unwrap();
        let _time = pos_lines.next().unwrap().unwrap();
        let _initial_fix = pos_lines.next().unwrap().unwrap();

        let read_air = |lines: &mut std::io::Lines<BufReader<std::net::TcpStream>>| {
            assert_eq!(lines.next().unwrap().unwrap(), "air");
            let mut stations = Vec::new();
            loop {
                let line = lines.next().unwrap().unwrap();
                if line == "end" {
                    return stations;
                }
                stations.push(line);
            }
        };

        let (mut radio_guest, _) = radio_listener.accept().unwrap();
        radio_guest.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut radio_lines = BufReader::new(radio_guest.try_clone().unwrap()).lines();
        assert_eq!(radio_lines.next().unwrap().unwrap(), "hello 1");
        radio_guest.write_all(b"hello 1\n").unwrap();
        // Initial Hamburg station list arrives on greet.
        let initial_air = read_air(&mut radio_lines);
        assert!(
            initial_air.iter().any(|l| l.contains("90.3")),
            "initial reception should list Hamburg 90.3 FM: {initial_air:?}"
        );

        // Moving 50 m updates PositionLink immediately without pushing a new Broadcast list;
        // repeating the exact same fix is deduplicated by `Car::move_to`.
        let nearby =
            Fix { latitude: start.parked().latitude + 0.00045, speed: 10.0, ..start.parked() };
        car.move_to(nearby, true);
        car.move_to(nearby, true);
        assert_eq!(
            pos_lines.next().unwrap().unwrap(),
            nac_gnss::protocol::HostMessage::Fix(nearby).to_string()
        );
        pos_guest.set_read_timeout(Some(Duration::from_millis(120))).unwrap();
        radio_guest.set_read_timeout(Some(Duration::from_millis(120))).unwrap();
        let is_timeout = |res: Option<std::io::Result<String>>| {
            matches!(
                res,
                Some(Err(err))
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    )
            )
        };
        assert!(is_timeout(pos_lines.next()), "identical fix must be deduplicated");
        assert!(
            is_timeout(radio_lines.next()),
            "moving < 250 m must not push a new Broadcast station list"
        );
        pos_guest.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        radio_guest.set_read_timeout(Some(Duration::from_secs(2))).unwrap();

        let munich = Fix {
            latitude: 48.1351,
            longitude: 11.5820,
            altitude: 519.0,
            speed: 20.0,
            course: 180.0,
        };
        car.move_to(munich, true);
        assert_eq!(
            pos_lines.next().unwrap().unwrap(),
            nac_gnss::protocol::HostMessage::Fix(munich).to_string()
        );
        let munich_air = read_air(&mut radio_lines);
        assert!(
            munich_air.iter().any(|l| l.contains("91.3")),
            "moving >= 250 m updates Broadcast reception to Munich 91.3 FM: {munich_air:?}"
        );
    }
}
