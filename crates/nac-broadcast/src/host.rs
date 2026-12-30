//! The host's side of the radio: where the car is, what is on air there, what the radio plays.
//!
//! [`Broadcast`] serves a running emulator's radio link: it tells the emulated tuners the
//! stations at the car's place ([`crate::reception`]) whenever they connect or the car moves,
//! and plays the station the first tuner receives or the hiss between FM stations
//! ([`crate::audio`]) when the DSP selects the tuner, at the volume and mute it sets. The titles
//! the station's stream announces become its radio text, as the broadcasters' own RDS encoders
//! do; the simulated traffic ([`crate::traffic`]) goes out with the stations that report it. Where
//! the car is belongs to its owner (the app, the `nac-broadcast` tool), which also tells the GNSS
//! receiver.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nac_dirana::dsp::Primary;
use nac_dirana::link::{GuestMessage, HostMessage, TunerState, VERSION};
use nac_dirana::radio::Reception as TunerReception;
use nac_dirana::rds::Traffic as TrafficMessage;
use nac_dirana::stations::{Band, Station};
use nac_link::{LinkClient, Traffic};

use crate::audio::{Output, Player, Reception, Tuning};
use crate::geo::Position;
use crate::reception::{self, Received};
use crate::streams::Directory;
use crate::traffic::Roads;
use crate::transmitter::Catalogue;

/// Emulator choice: the car's amplifier, calibrated so the unit's maximum volume (30,
/// a DSP gain of `MAIN_REFERENCE` on FM) reaches full scale on the PC.
const AMPLIFIER_GAIN: f32 = 1.0 / nac_dirana::dsp::MAIN_REFERENCE;

/// How often the simulated traffic is looked at.
const TRAFFIC_TICK: Duration = Duration::from_secs(5);

/// The gain at the amplifier's output, before the player limits it to full scale.
fn output_gain(primary: Primary) -> f32 {
    primary.radio_level() * AMPLIFIER_GAIN
}

/// What the service works with.
#[derive(Clone, Debug)]
pub struct Settings {
    pub catalogue: Arc<Catalogue>,
    /// Where the radio's sound goes; `None`: silence.
    pub sound: Option<Sound>,
    /// Whether there is simulated traffic on the roads.
    pub traffic: bool,
}

/// Where the radio's sound goes, and the optional local cache for stream lookups layered over
/// the bundled stream table.
#[derive(Clone, Debug)]
pub struct Sound {
    pub output: Output,
    pub streams: Option<PathBuf>,
}

/// The radio of a running emulator, served on threads of its own until dropped.
pub struct Broadcast {
    events: Sender<Event>,
}

enum Event {
    /// A line from the emulated tuners.
    Radio(String),
    Moved(Position),
    /// Traffic on the roads, or clear ones.
    Traffic(bool),
    /// A programme's stream announced a title.
    Title {
        programme: String,
        title: String,
    },
    Close,
}

impl Broadcast {
    /// Serves the radio link at `radio`, the car at `place`.
    pub fn start(settings: Settings, place: Position, radio: SocketAddr) -> Self {
        let (events, inbox) = mpsc::channel();
        let to_service = events.clone();
        let radio = LinkClient::spawn_receiving(
            radio,
            HostMessage::Hello { version: VERSION }.line(),
            |line| matches!(GuestMessage::parse(line), Ok(Some(GuestMessage::Hello { .. }))),
            Arc::new(Traffic::default()),
            move |line| {
                let _ = to_service.send(Event::Radio(line.to_owned()));
            },
        );
        let player = settings.sound.map(|Sound { output, streams }| {
            let to_service = events.clone();
            let titles = move |programme: &str, title: &str| {
                let (programme, title) = (programme.to_owned(), title.to_owned());
                let _ = to_service.send(Event::Title { programme, title });
            };
            Player::spawn(
                output,
                Directory::with_defaults(streams, crate::bundled::streams()),
                Arc::new(titles),
            )
        });
        let since_1970 = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let mut roads = Roads::new(since_1970.as_nanos() as u64);
        roads.switch(settings.traffic);
        let service = Service {
            catalogue: settings.catalogue,
            place,
            air: Vec::new(),
            told: Vec::new(),
            titles: HashMap::new(),
            started: Instant::now(),
            roads,
            messages: Vec::new(),
            tuner: TunerState { channel: None, snr: None },
            primary: Primary::RESET,
            radio,
            player,
        };
        let spawned =
            thread::Builder::new().name("broadcast".into()).spawn(move || service.run(&inbox));
        if let Err(err) = spawned {
            log::error!("starting the broadcast service: {err}");
        }
        Broadcast { events }
    }

    /// The car is at `place` now.
    pub fn move_to(&self, place: Position) {
        let _ = self.events.send(Event::Moved(place));
    }

    /// Puts simulated traffic on the roads, or clears them.
    pub fn set_traffic(&self, on: bool) {
        let _ = self.events.send(Event::Traffic(on));
    }
}

impl Drop for Broadcast {
    fn drop(&mut self) {
        let _ = self.events.send(Event::Close);
    }
}

/// The service's state, on its thread.
struct Service {
    catalogue: Arc<Catalogue>,
    place: Position,
    /// The stations on air at the car, and those the tuners were last told of (with the
    /// radio texts they were told).
    air: Vec<Received>,
    told: Vec<Received>,
    /// The titles programmes' streams last announced.
    titles: HashMap<String, String>,
    /// The clock of `roads`, the traffic on them, and the messages on air about it.
    started: Instant,
    roads: Roads,
    messages: Vec<TrafficMessage>,
    /// What the first tuner receives, and the DSP's channel it plays on.
    tuner: TunerState,
    primary: Primary,
    radio: LinkClient,
    player: Option<Player>,
}

impl Service {
    fn run(mut self, inbox: &Receiver<Event>) {
        self.messages = self.roads.messages();
        // The tuners are told once they say hello.
        self.air = reception::on_air(&self.catalogue, &self.place);
        loop {
            self.pass_time();
            match inbox.recv_timeout(TRAFFIC_TICK) {
                Ok(Event::Radio(line)) => self.radio_says(&line),
                Ok(Event::Moved(place)) => {
                    self.place = place;
                    self.receive_where_the_car_is();
                }
                Ok(Event::Traffic(on)) => self.roads.switch(on),
                Ok(Event::Title { programme, title }) => {
                    log::info!("radio: {programme} plays {title}");
                    self.titles.insert(programme, title);
                    self.tell_air();
                }
                Err(RecvTimeoutError::Timeout) => {}
                Ok(Event::Close) | Err(RecvTimeoutError::Disconnected) => {
                    log::info!("radio: the broadcast service stopped");
                    return;
                }
            }
        }
    }

    /// Lets time pass on the roads, and tells the tuners what is new there.
    fn pass_time(&mut self) {
        self.roads.advance(self.started.elapsed().as_secs() as u32);
        let messages = self.roads.messages();
        if messages != self.messages {
            log::info!("radio: {} traffic messages on air", messages.len());
            self.messages = messages;
            self.tell_air();
        }
    }

    /// Works out what is on air where the car is, and tells the tuners.
    fn receive_where_the_car_is(&mut self) {
        self.air = reception::on_air(&self.catalogue, &self.place);
        self.tell_air();
        self.play();
    }

    fn radio_says(&mut self, line: &str) {
        match GuestMessage::parse(line) {
            Ok(Some(GuestMessage::Hello { .. })) => {
                self.told.clear();
                self.tell_air();
            }
            Ok(Some(GuestMessage::Tuner { tuner: 0, state })) => {
                self.tuner = state;
                self.play();
            }
            Ok(Some(GuestMessage::Primary(primary))) => {
                log::debug!("radio: the DSP's primary channel is {line:?}");
                self.primary = primary;
                if let Some(player) = &self.player {
                    player.set_gain(output_gain(primary));
                }
                self.play();
            }
            Ok(_) => {}
            Err(err) => log::warn!("radio link: {err}"),
        }
    }

    /// Sends the stations on air, each with the title its programme plays as its radio text and
    /// the traffic messages if it reports them, unless the tuners would receive them as they do.
    fn tell_air(&mut self) {
        let air: Vec<Received> = self
            .air
            .iter()
            .cloned()
            .map(|mut received| {
                let transmitter = &self.catalogue.transmitters()[received.transmitter];
                if let Some(rds) = &mut received.station.programme {
                    if let Some(title) = self.titles.get(&transmitter.programme) {
                        rds.text = reception::rds_text(title);
                    }
                    if transmitter.tmc {
                        rds.traffic.clone_from(&self.messages);
                    }
                }
                received
            })
            .collect();
        if !reception::differs(&self.told, &air) {
            return;
        }
        self.radio.send(HostMessage::Air.line());
        for received in &air {
            self.radio.send(HostMessage::Station(received.station.clone()).line());
        }
        self.radio.send(HostMessage::End.line());
        self.told = air;
    }

    /// Plays the first tuner's station or the hiss between FM stations while the DSP
    /// selects it. Muting the sound leaves the stream running.
    fn play(&self) {
        let Some(player) = &self.player else { return };
        let radio = self.tuner.channel.filter(|_| self.primary.plays_radio());
        let tuning = match (radio, self.tuner.snr) {
            (Some(channel), Some(snr)) => {
                let stations: Vec<Station> = self.told.iter().map(|r| r.station.clone()).collect();
                TunerReception::at(channel, &stations).station.map(|(index, _)| {
                    let transmitter = self.told[index].transmitter;
                    let programme = self.catalogue.transmitters()[transmitter].programme.clone();
                    Tuning::Station { programme, reception: Reception { band: channel.band, snr } }
                })
            }
            (Some(channel), None) if channel.band == Band::Fm => Some(Tuning::Noise),
            _ => None,
        };
        player.tune(tuning);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nac_dirana::dsp::TUNER;

    #[test]
    fn reset_primary_channel_is_silent() {
        assert_eq!(output_gain(Primary::RESET), 0.0);
    }

    #[test]
    fn maximum_radio_volume_reaches_full_scale() {
        let radio = Primary { source: Some(TUNER), muted: false, gain: 0.0630 };
        assert!((output_gain(radio) - 1.0).abs() < 0.001);
    }

    #[test]
    fn the_default_radio_volume_is_about_25_db_below_full_scale() {
        let radio = Primary { source: Some(TUNER), muted: false, gain: 0.0036 };
        assert!((output_gain(radio) - 0.057).abs() < 0.001);
    }
}
