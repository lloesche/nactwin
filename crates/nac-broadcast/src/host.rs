//! The host's side of the radio: where the car is, what is on air there, what the radio plays.
//!
//! [`Broadcast`] serves a running emulator's radio link: it tells the emulated tuners the
//! stations at the car's place ([`crate::reception`]) whenever they connect or the car moves,
//! and plays the station the first tuner receives ([`crate::audio`]) when the unit's audio DSP
//! has the tuner on its primary channel, muted and at the volume the DSP gives it. The titles
//! the station's stream announces become its radio text, as the broadcasters' own RDS encoders
//! do. Where the car is belongs to its owner (the app, the `nac-broadcast` tool), which also
//! tells the GNSS receiver.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use nac_dirana::dsp::Primary;
use nac_dirana::link::{GuestMessage, HostMessage, TunerState, VERSION};
use nac_dirana::radio::Reception as TunerReception;
use nac_dirana::stations::Station;
use nac_link::{LinkClient, Traffic};

use crate::audio::{Output, Player, Reception, Tuning};
use crate::geo::Position;
use crate::reception::{self, Received};
use crate::streams::Directory;
use crate::transmitter::Catalogue;

/// What the service works with.
#[derive(Clone, Debug)]
pub struct Settings {
    pub catalogue: Arc<Catalogue>,
    /// Where the radio's sound goes; `None`: silence.
    pub sound: Option<Sound>,
}

/// Where the radio's sound goes, and where the streams found are cached.
#[derive(Clone, Debug)]
pub struct Sound {
    pub output: Output,
    pub streams: PathBuf,
}

/// The radio of a running emulator, served on threads of its own until dropped.
pub struct Broadcast {
    events: Sender<Event>,
}

enum Event {
    /// A line from the emulated tuners.
    Radio(String),
    Moved(Position),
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
            Player::spawn(output, Directory::open(streams), Arc::new(titles))
        });
        let service = Service {
            catalogue: settings.catalogue,
            place,
            air: Vec::new(),
            told: Vec::new(),
            titles: HashMap::new(),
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
    /// What the first tuner receives, and the DSP's channel it plays on.
    tuner: TunerState,
    primary: Primary,
    radio: LinkClient,
    player: Option<Player>,
}

impl Service {
    fn run(mut self, inbox: &Receiver<Event>) {
        self.receive_where_the_car_is();
        loop {
            match inbox.recv() {
                Ok(Event::Radio(line)) => self.radio_says(&line),
                Ok(Event::Moved(place)) => {
                    self.place = place;
                    self.receive_where_the_car_is();
                }
                Ok(Event::Title { programme, title }) => {
                    log::info!("radio: {programme} plays {title}");
                    self.titles.insert(programme, title);
                    self.tell_air();
                }
                Ok(Event::Close) | Err(_) => {
                    log::info!("radio: the broadcast service stopped");
                    return;
                }
            }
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
                    player.set_gain(primary.radio_level());
                }
                self.play();
            }
            Ok(_) => {}
            Err(err) => log::warn!("radio link: {err}"),
        }
    }

    /// Sends the stations on air, each with the title its programme plays as its radio text,
    /// unless the tuners would receive them as they do.
    fn tell_air(&mut self) {
        let air: Vec<Received> = self
            .air
            .iter()
            .cloned()
            .map(|mut received| {
                let programme = &self.catalogue.transmitters()[received.transmitter].programme;
                if let (Some(rds), Some(title)) =
                    (&mut received.station.programme, self.titles.get(programme))
                {
                    rds.text = reception::rds_text(title);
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

    /// Plays what the first tuner receives while the DSP has it on the primary channel: the
    /// station it takes, of those it was told of, as the chip works it out. (Muted or turned
    /// down, the stream goes on, as the tuner does.)
    fn play(&self) {
        let Some(player) = &self.player else { return };
        let radio = self.tuner.channel.zip(self.tuner.snr).filter(|_| self.primary.plays_radio());
        let tuning = radio.and_then(|(channel, snr)| {
            let stations: Vec<Station> = self.told.iter().map(|r| r.station.clone()).collect();
            let (index, _) = TunerReception::at(channel, &stations).station?;
            let transmitter = self.told[index].transmitter;
            let programme = self.catalogue.transmitters()[transmitter].programme.clone();
            Some(Tuning { programme, reception: Reception { band: channel.band, snr } })
        });
        player.tune(tuning);
    }
}
