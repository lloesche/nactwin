//! A simulated iPhone on a USB/IP server of its own.
//!
//! It is what the firmware first sees (an iPod-like device whose capabilities include CarPlay)
//! until the vendor request that gives it a car's configurations. Then it leaves the bus for a
//! moment and returns with a multiplexor and two network functions. Behind the multiplexor is
//! lockdown, which has to be paired with, and a carkit service that speaks
//! iAP2. The first network takes frames once somebody reads its notifications, and a neighbour on it
//! answers pings. There the iPhone looks for the head unit's CarPlay service from then on, and
//! connects to it once it is announced and the unit has logged on; but not again after such a
//! session, until it is asked for its CarPlay mode anew. The second network has to be left alone.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use nac_link::usbip::server::{encode_import, encode_refusal, read_import};
use nac_link::usbip::{DEVICE_ERROR, ImportedDevice, NO_DEVICE};
use nac_link::usbredir::{Setup, Speed};

use super::lockdown::{Service, Trust};
use super::network::{self, Network};
use super::urbs::{Device, Incoming, Urbs};
use super::{Descriptors, bulk, configuration, descriptor, iap2, interface};
use crate::host::lock;
use crate::pairing::PairingStore;
use crate::requests::{CAPABILITIES, CARPLAY_MODE, ROLE_SWITCH};

/// How long it is away while it changes its configurations.
const AWAY: Duration = Duration::from_millis(500);
const SERIAL: &str = "SIMULATEDPHONE0001";
/// The value of the configuration with CarPlay's functions.
const CARPLAY: u8 = 6;
const MUX_IN: u8 = 5;
const MUX_OUT: u8 = 4;
/// The IN and OUT endpoints of the networks in the configuration without network sharing, and in
/// [`CARPLAY`].
const NETWORKS_WITHOUT_SHARING: [(u8, u8); 2] = [(7, 5), (8, 6)];
const NETWORKS: [(u8, u8); 2] = [(8, 6), (9, 7)];
/// The endpoints of their notifications.
const STATUS: [u8; 2] = [10, 11];
/// The networks' control interfaces in [`CARPLAY`].
const CONTROL_INTERFACES: [u8; 2] = [3, 5];

/// What a simulated iPhone fails to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Being handed over by its server, though it is there.
    Import,
    /// Keeping its CarPlay mode when it is handed over: the server restarts its port, as
    /// `usbipd-win` does.
    Port,
    /// Coming back with CarPlay's configurations when it is asked for its CarPlay mode.
    Mode,
    /// Answering the control request of this number.
    Request(u8),
    /// Taking the control request of this number: it refuses it.
    Refusal(u8),
    /// Answering anything through its multiplexor.
    Multiplexor,
    /// Answering lockdown's requests.
    Lockdown,
    /// Answering iAP2.
    Service,
    /// Keeping its iAP2 connection when it is sent something.
    OpenService,
    /// Taking iAP2: its connection has no room.
    Room,
    /// Accepting what the head unit says it is.
    Identification,
    /// Accepting the head unit's authentication.
    Authentication,
    /// Taking frames from its network.
    Network,
    /// The same, but it refuses them.
    Frames,
    /// Sending its network's notifications: it refuses to.
    Notifications,
    /// Looking for the head unit's CarPlay service.
    Search,
    /// Ending its multiplexor's packets where they end: four more bytes follow each.
    ExtraBytes,
}

/// A simulated iPhone, plugged in for as long as the program runs.
pub struct SimulatedPhone {
    server: SocketAddr,
    state: Arc<Mutex<State>>,
}

struct State {
    carplay: bool,
    back_at: Instant,
    configured: u8,
    role_switches: u32,
    iap: Vec<u8>,
    iap_side: iap2::PhoneSide,
    /// The Ethernet frames that have come to its first network.
    frames: Vec<Vec<u8>>,
    /// Whether its second network was started.
    shares_network: bool,
    /// Whether it has a connection to the head unit's CarPlay service.
    is_connected: bool,
    /// Whether CarPlay has run since it was asked for its CarPlay mode: it doesn't start there again.
    is_spent: bool,
    trust: Trust,
    /// The host's connection, while there is one.
    connection: Option<TcpStream>,
    unplugged: bool,
    /// How often it has come to the bus.
    arrivals: u32,
    fault: Option<Fault>,
    has_ignored_a_request: bool,
}

impl SimulatedPhone {
    pub const BUS_ID: &str = "1-1";
    /// The Ethernet address of the neighbour on its first network.
    pub const NEIGHBOUR: [u8; 6] = [2, 0, 0, 0, 0, 1];

    pub fn plug_in() -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let server = listener.local_addr()?;
        let state = Arc::new(Mutex::new(State {
            carplay: false,
            back_at: Instant::now(),
            configured: 0,
            role_switches: 0,
            iap: Vec::new(),
            iap_side: iap2::PhoneSide::new(CONTROL_INTERFACES[0]),
            frames: Vec::new(),
            shares_network: false,
            is_connected: false,
            is_spent: false,
            trust: Trust::new(),
            connection: None,
            unplugged: false,
            arrivals: 1,
            fault: None,
            has_ignored_a_request: false,
        }));
        let served = Arc::clone(&state);
        thread::spawn(move || {
            for connection in listener.incoming().flatten() {
                // A server ends a conversation by closing it, whatever the reason.
                let _ = serve(connection, &served);
            }
        });
        Ok(Self { server, state })
    }

    /// Pairs it with this computer, as if its user had been asked before, and adds that to
    /// `pairings`.
    pub fn pair(&self, pairings: &PairingStore) -> io::Result<()> {
        pairings.save(SERIAL, lock(&self.state).trust.pair())
    }

    /// Has its user never answer whether to trust the computer.
    pub fn ignore_trust(&self) {
        lock(&self.state).trust.asks = u32::MAX;
    }

    /// Has its user choose not to trust the computer.
    pub fn deny_trust(&self) {
        lock(&self.state).trust.is_denied = true;
    }

    /// Whether it has asked its user to trust the computer, after [`Self::ignore_trust`].
    pub fn has_asked_for_trust(&self) -> bool {
        lock(&self.state).trust.asks < u32::MAX
    }

    /// Has it fail in this way from now on, or not any more.
    pub fn set_fault(&self, fault: Option<Fault>) {
        lock(&self.state).fault = fault;
    }

    /// Whether it has left a request unanswered, after [`Fault::Request`].
    pub fn has_ignored_a_request(&self) -> bool {
        lock(&self.state).has_ignored_a_request
    }

    /// Refuses the next requests for its key or a lockdown session with these errors.
    pub fn refuse_sessions(&self, errors: &[&'static str]) {
        lock(&self.state).trust.refusals.extend(errors);
    }

    /// Pulls its cable.
    pub fn unplug(&self) {
        let mut state = lock(&self.state);
        state.unplugged = true;
        if let Some(connection) = state.connection.take() {
            let _ = connection.shutdown(Shutdown::Both);
        }
    }

    pub fn server(&self) -> SocketAddr {
        self.server
    }

    /// A descriptor as the PC's hub has it, without a connection, and which of its arrivals it is
    /// from; `None` while it isn't there.
    pub fn descriptor(&self, value: u16) -> Option<(Vec<u8>, u32)> {
        let state = lock(&self.state);
        if state.unplugged || Instant::now() < state.back_at {
            return None;
        }
        Some((Phone::descriptors(state.carplay).get(value)?, state.arrivals))
    }

    /// How often it has come to the bus, the time it is on its way included.
    pub fn arrivals(&self) -> u32 {
        lock(&self.state).arrivals
    }

    /// Plugs it in again, in its ordinary mode.
    pub fn replug(&self) {
        let mut state = lock(&self.state);
        (state.carplay, state.unplugged, state.is_spent) = (false, false, false);
        state.arrivals += 1;
    }

    /// The interface for CarPlay in the identification it has accepted.
    pub fn identified_interface(&self) -> Option<u8> {
        lock(&self.state).iap_side.identified
    }

    /// Whether it has a connection to the head unit's CarPlay service.
    pub fn is_connected(&self) -> bool {
        lock(&self.state).is_connected
    }

    /// Whether its second network was started, which makes it a personal hotspot.
    pub fn shares_network(&self) -> bool {
        lock(&self.state).shares_network
    }

    /// How often it was asked to become the USB host, which it can't on a PC's port.
    pub fn role_switches(&self) -> u32 {
        lock(&self.state).role_switches
    }

    /// What its iAP2 service has been sent so far.
    pub fn received_iap(&self) -> Vec<u8> {
        lock(&self.state).iap.clone()
    }

    /// The Ethernet frames that have come to its first network.
    pub fn received_frames(&self) -> Vec<Vec<u8>> {
        lock(&self.state).frames.clone()
    }
}

/// Serves one import of the iPhone until its host closes the connection.
fn serve(mut connection: TcpStream, state: &Mutex<State>) -> io::Result<()> {
    connection.set_nodelay(true)?;
    let known = read_import(&mut connection)? == SimulatedPhone::BUS_ID;
    {
        let mut state = lock(state);
        if !known || state.unplugged || Instant::now() < state.back_at {
            return connection.write_all(&encode_refusal(NO_DEVICE));
        }
        if state.fault == Some(Fault::Import) {
            return connection.write_all(&encode_refusal(DEVICE_ERROR));
        }
        state.connection = Some(connection.try_clone()?);
        state.carplay &= state.fault != Some(Fault::Port);
    }
    let mut phone = Phone::new(state);
    connection.write_all(&encode_import(&ImportedDevice {
        bus_id: SimulatedPhone::BUS_ID.to_owned(),
        busnum: 1,
        devnum: 1,
        speed: Speed::High,
        vendor_id: 0x05ac,
        product_id: 0x12a8,
        device_version: 0x0100,
        class: 0,
        subclass: 0,
        protocol: 0,
        configuration: 1,
        num_configurations: phone.descriptors.configurations.len() as u8,
    }))?;
    let incoming = Incoming::new(&connection)?;
    let mut urbs = Urbs::default();
    while !phone.leaving
        && let Some(data) = incoming.next()
    {
        connection.write_all(&urbs.feed(&mut phone, &data))?;
    }
    Ok(())
}

struct Phone<'a> {
    state: &'a Mutex<State>,
    descriptors: Descriptors,
    leaving: bool,
    mux: Mux,
    network: Network,
    /// Whether somebody has read its network's notifications: it takes no frames before.
    is_open: bool,
    /// Whether it was [`State::is_spent`] when it was taken.
    is_spent: bool,
}

impl<'a> Phone<'a> {
    /// As an iPhone has them.
    fn descriptors(carplay: bool) -> Descriptors {
        // The interface of an iPod's controls, which the firmware looks for.
        let controls = [
            interface(0, 0, 1, [3, 0, 0]),
            descriptor(0x21, &[0x11, 1, 0, 1, 0x22, 4, 0]),
            descriptor(5, &[0x83, 3, 64, 0, 4]),
        ];
        let photos = interface(0, 0, 0, [6, 1, 1]);
        let mux = interface(1, 0, 2, [0xff, 0xfe, 2]);
        let with_mux = [photos.clone(), mux, bulk(MUX_OUT), bulk(0x80 | MUX_IN)];
        let sharing = [&with_mux[..], &[interface(2, 0, 0, [0xff, 0xfd, 1])]].concat();
        let mut configurations = vec![
            configuration(1, 1, &[photos]),
            configuration(2, 1, &controls),
            configuration(3, 2, &with_mux),
            configuration(4, 3, &sharing),
        ];
        if carplay {
            // Without its network sharing, and with it.
            for (value, first, mut functions, networks) in [
                (CARPLAY - 1, 2, with_mux.to_vec(), NETWORKS_WITHOUT_SHARING),
                (CARPLAY, CONTROL_INTERFACES[0], sharing.clone(), NETWORKS),
            ] {
                let networks = (first..).step_by(2).zip(networks).zip(STATUS);
                for ((number, (endpoint_in, endpoint_out)), status) in networks {
                    functions.extend(network::interfaces(
                        number,
                        0x80 | status,
                        0x80 | endpoint_in,
                        endpoint_out,
                    ));
                }
                configurations.push(configuration(value, first + 4, &functions));
            }
        }
        Descriptors::new(0x05ac, 0x12a8, configurations, SERIAL)
    }

    fn new(state: &'a Mutex<State>) -> Self {
        let (carplay, is_spent) = {
            let mut state = lock(state);
            state.iap_side = iap2::PhoneSide::new(CONTROL_INTERFACES[0]);
            state.is_connected = false;
            (state.carplay, state.is_spent)
        };
        Self {
            state,
            descriptors: Self::descriptors(carplay),
            leaving: false,
            mux: Mux::default(),
            network: Network::new(SimulatedPhone::NEIGHBOUR),
            is_open: false,
            is_spent,
        }
    }
}

impl Phone<'_> {
    fn takes_frames(&self) -> bool {
        self.is_open && lock(self.state).fault != Some(Fault::Network)
    }
}

impl Device for Phone<'_> {
    fn control(&mut self, setup: Setup, _: &[u8]) -> Option<Vec<u8>> {
        let mut state = lock(self.state);
        if state.fault == Some(Fault::Refusal(setup.request)) {
            return None;
        }
        match (setup.request_type, setup.request) {
            (0x80, 0x06) => self.descriptors.get(setup.value),
            // An empty report descriptor, and whatever else a HID driver asks for.
            (0x81, 0x06) => Some(vec![0; 4]),
            (0x21, _) => Some(Vec::new()),
            (0x00, 0x09) => {
                state.configured = setup.value as u8;
                Some(Vec::new())
            }
            // An interface's alternate setting.
            (0x01, 0x0b) => {
                state.shares_network |= setup.index >= CONTROL_INTERFACES[1].into();
                Some(Vec::new())
            }
            // The reset of its port.
            (0x23, 0x03) => Some(Vec::new()),
            // Its capabilities: CarPlay.
            (0xc0, CAPABILITIES) => Some(vec![1, 0, 0, 0]),
            (0x40, ROLE_SWITCH) => {
                state.role_switches += 1;
                Some(Vec::new())
            }
            _ if setup == CARPLAY_MODE => {
                (state.carplay, state.is_spent) = (state.fault != Some(Fault::Mode), false);
                state.back_at = Instant::now() + AWAY;
                state.arrivals += 1;
                self.leaving = true;
                Some(vec![0])
            }
            (0xa1, _) if state.configured == CARPLAY => network::control(setup),
            _ => None,
        }
    }

    fn ignores(&self, setup: Setup) -> bool {
        let mut state = lock(self.state);
        let ignores = state.fault == Some(Fault::Request(setup.request));
        state.has_ignored_a_request |= ignores;
        ignores
    }

    fn accepts(&mut self, endpoint: u8) -> bool {
        endpoint == MUX_OUT || self.takes_frames()
    }

    fn stalls(&self, endpoint: u8) -> bool {
        let refused = match lock(self.state).fault {
            Some(Fault::Frames) => NETWORKS[0].1,
            Some(Fault::Notifications) => 0x80 | STATUS[0],
            _ => return false,
        };
        endpoint == refused
    }

    fn receive(&mut self, endpoint: u8, data: Vec<u8>) {
        let mut state = lock(self.state);
        assert_eq!(state.configured, CARPLAY);
        match endpoint {
            MUX_OUT => self.mux.receive(&data, &mut state),
            endpoint if endpoint == NETWORKS[0].1 => {
                let takes_carplay = state.iap_side.takes_carplay();
                state.frames.extend(self.network.receive(&data, takes_carplay));
                state.is_connected = self.network.is_connected;
                state.is_spent |= state.is_connected;
            }
            endpoint => panic!("data for endpoint {endpoint}"),
        }
    }

    fn send(&mut self, endpoint: u8) -> Option<Vec<u8>> {
        match endpoint {
            MUX_IN => self.mux.packets.pop_front(),
            endpoint if endpoint == STATUS[0] => {
                if std::mem::replace(&mut self.is_open, true) {
                    return None;
                }
                if !self.is_spent && lock(self.state).fault != Some(Fault::Search) {
                    self.network.search(Instant::now());
                }
                Some(network::connected())
            }
            endpoint if endpoint == NETWORKS[0].0 => self.network.send(Instant::now()),
            _ => None,
        }
    }
}

/// The iPhone's side of the multiplexor, with its connections by the host's port.
#[derive(Default)]
struct Mux {
    received: Vec<u8>,
    packets: VecDeque<Vec<u8>>,
    sent: u16,
    connections: HashMap<u16, Connection>,
}

struct Connection {
    service: Service,
    port: u16,
    sent: u32,
    received: u32,
}

impl Mux {
    fn receive(&mut self, data: &[u8], state: &mut State) {
        if state.fault == Some(Fault::Multiplexor) {
            return;
        }
        self.received.extend_from_slice(data);
        while let Some(header) = self.received.get(..8) {
            let length = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
            if self.received.len() < length {
                return;
            }
            let packet: Vec<_> = self.received.drain(..length).collect();
            match packet[3] {
                // The version, sent back.
                0 => self.push(packet, state.fault),
                2 => assert_eq!(packet[8..12], [0xfe, 0xed, 0xfa, 0xce]),
                6 => self.segment(&packet[16..], state),
                protocol => panic!("usbmux protocol {protocol}"),
            }
        }
    }

    fn segment(&mut self, segment: &[u8], state: &mut State) {
        let host = u16::from_be_bytes([segment[0], segment[1]]);
        let port = u16::from_be_bytes([segment[2], segment[3]]);
        let sequence = u32::from_be_bytes([segment[4], segment[5], segment[6], segment[7]]);
        let (flags, data) = (segment[13], &segment[20..]);
        if flags & 0x04 != 0 {
            self.connections.remove(&host);
        } else if flags & 0x02 != 0 {
            let service = Service::new(port, &state.trust);
            let service = service.unwrap_or_else(|| panic!("a connection to port {port}"));
            let received = sequence.wrapping_add(1);
            self.connections.insert(host, Connection { service, port, sent: 0, received });
            self.reply(host, 0x12, &[], state.fault);
        } else if !data.is_empty()
            && let Some(connection) = self.connections.get_mut(&host)
        {
            assert_eq!(sequence, connection.received, "nothing is lost on a cable");
            connection.received = sequence.wrapping_add(data.len() as u32);
            let State { trust, iap, iap_side, fault, .. } = state;
            let fault = *fault;
            let mut answer = connection.service.feed(data, trust, |data| {
                iap.extend_from_slice(data);
                let is_silent = fault == Some(Fault::Service);
                if is_silent { Vec::new() } else { iap_side.feed(data, fault) }
            });
            if !connection.service.is_carkit && fault == Some(Fault::Lockdown) {
                answer.clear();
            }
            let ends = connection.service.is_carkit
                && fault == Some(Fault::OpenService)
                && !iap.is_empty();
            self.reply(host, if ends { 0x11 } else { 0x10 }, &answer, state.fault);
        }
    }

    fn reply(&mut self, host: u16, flags: u8, data: &[u8], fault: Option<Fault>) {
        let connection = self.connections.get_mut(&host).expect("an open connection");
        let is_full = connection.service.is_carkit && fault == Some(Fault::Room);
        let mut packet = [6, 36 + data.len() as u32, 0].map(u32::to_be_bytes).concat();
        packet.extend(self.sent.to_be_bytes());
        packet.extend([0; 2]);
        packet.extend(connection.port.to_be_bytes());
        packet.extend(host.to_be_bytes());
        packet.extend(connection.sent.to_be_bytes());
        packet.extend(connection.received.to_be_bytes());
        packet.extend([0x50, flags, if is_full { 0 } else { 2 }, 0, 0, 0, 0, 0]);
        packet.extend_from_slice(data);
        self.sent = self.sent.wrapping_add(1);
        let counted = data.len() as u32 + u32::from(flags & 0x02 != 0);
        connection.sent = connection.sent.wrapping_add(counted);
        self.push(packet, fault);
    }

    /// Sends a packet as several transfers, as an iPhone sends what is longer than its buffers.
    fn push(&mut self, mut packet: Vec<u8>, fault: Option<Fault>) {
        if fault == Some(Fault::ExtraBytes) {
            packet.extend([0; 4]);
        }
        self.packets.extend(packet.chunks(1000).map(<[u8]>::to_vec));
    }
}
