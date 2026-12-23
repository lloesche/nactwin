//! A simulated iPhone on a USB/IP server of its own.
//!
//! It is what the firmware first sees (an iPod-like device whose capabilities include CarPlay)
//! until the vendor request that gives it a car's configurations. Then it leaves the bus for a
//! moment and returns with a multiplexor and two network functions. Behind the multiplexor is
//! lockdown, which has to be paired with, and a carkit service that echoes. On each network a
//! neighbour answers pings.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use nac_link::usbip::server::{encode_import, encode_refusal, read_import};
use nac_link::usbip::{DEVICE_ERROR, ImportedDevice, NO_DEVICE};
use nac_link::usbredir::{Setup, Speed};

use super::lockdown::{Service, Trust};
use super::network::{self, Network};
use super::urbs::{Device, Urbs};
use super::{Descriptors, bulk, configuration, descriptor, interface};
use crate::host::lock;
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

/// A simulated iPhone, plugged in for as long as the program runs.
pub struct SimulatedPhone {
    server: SocketAddr,
    state: Arc<Mutex<State>>,
}

struct State {
    carplay: bool,
    /// Whether the server restarts the port of a device it hands over, as `usbipd-win` does.
    restarts_port: bool,
    back_at: Instant,
    configured: u8,
    role_switches: u32,
    iap: Vec<u8>,
    /// The Ethernet frames that have come to each network.
    frames: [Vec<Vec<u8>>; 2],
    trust: Trust,
    /// Whether carkit closes its connection when it is sent something.
    ends_service: bool,
    /// The host's connection, while there is one.
    connection: Option<TcpStream>,
    unplugged: bool,
    /// Whether its server has it but can't hand it over.
    fails: bool,
    /// Whether it comes back as it was when it is asked for CarPlay's configurations.
    stays: bool,
    /// How often it has come to the bus.
    arrivals: u32,
}

impl SimulatedPhone {
    pub const BUS_ID: &str = "1-1";
    /// The Ethernet addresses of the neighbours on its two networks.
    pub const NEIGHBOURS: [[u8; 6]; 2] = [[2, 0, 0, 0, 0, 1], [2, 0, 0, 0, 0, 2]];

    pub fn plug_in() -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let server = listener.local_addr()?;
        let state = Arc::new(Mutex::new(State {
            carplay: false,
            restarts_port: false,
            back_at: Instant::now(),
            configured: 0,
            role_switches: 0,
            iap: Vec::new(),
            frames: Default::default(),
            trust: Trust::new(),
            ends_service: false,
            connection: None,
            unplugged: false,
            fails: false,
            stays: false,
            arrivals: 1,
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

    /// Makes its server restart its port at every import: it forgets CarPlay's configurations.
    pub fn restart_port_at_import(&self) {
        lock(&self.state).restarts_port = true;
    }

    /// Has its user never answer whether to trust the computer.
    pub fn ignore_trust(&self) {
        lock(&self.state).trust.asks = u32::MAX;
    }

    /// Whether it has asked its user to trust the computer, after [`Self::ignore_trust`].
    pub fn has_asked_for_trust(&self) -> bool {
        lock(&self.state).trust.asks < u32::MAX
    }

    /// Refuses the next requests for a lockdown session with these errors.
    pub fn refuse_sessions(&self, errors: &[&'static str]) {
        lock(&self.state).trust.refusals.extend(errors);
    }

    /// Whether it ends its iAP2 service when that is sent something.
    pub fn end_service(&self, ends: bool) {
        lock(&self.state).ends_service = ends;
    }

    /// Pulls its cable.
    pub fn unplug(&self) {
        let mut state = lock(&self.state);
        state.unplugged = true;
        if let Some(connection) = state.connection.take() {
            let _ = connection.shutdown(Shutdown::Both);
        }
    }

    /// Makes its server refuse it from now on, though it is there.
    pub fn fail(&self) {
        lock(&self.state).fails = true;
    }

    pub fn server(&self) -> SocketAddr {
        self.server
    }

    /// A descriptor as the PC's hub has it, without a connection; `None` while it isn't there.
    pub fn descriptor(&self, value: u16) -> Option<Vec<u8>> {
        let carplay = {
            let state = lock(&self.state);
            if state.unplugged || Instant::now() < state.back_at {
                return None;
            }
            state.carplay
        };
        Phone::descriptors(carplay).get(value)
    }

    /// How often it has come to the bus, the time it is on its way included.
    pub fn arrivals(&self) -> u32 {
        lock(&self.state).arrivals
    }

    /// Makes it ignore the request for CarPlay's configurations.
    pub fn ignore_carplay_mode(&self) {
        lock(&self.state).stays = true;
    }

    /// Plugs it in again, in its ordinary mode.
    pub fn replug(&self) {
        let mut state = lock(&self.state);
        (state.carplay, state.unplugged) = (false, false);
        state.arrivals += 1;
    }

    /// How often it was asked to become the USB host, which it can't on a PC's port.
    pub fn role_switches(&self) -> u32 {
        lock(&self.state).role_switches
    }

    /// What its iAP2 service has been sent so far.
    pub fn received_iap(&self) -> Vec<u8> {
        lock(&self.state).iap.clone()
    }

    /// The Ethernet frames that have come to its first or second network.
    pub fn received_frames(&self, network: usize) -> Vec<Vec<u8>> {
        lock(&self.state).frames[network].clone()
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
        if state.fails {
            return connection.write_all(&encode_refusal(DEVICE_ERROR));
        }
        state.connection = Some(connection.try_clone()?);
        state.carplay &= !state.restarts_port;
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
    let mut urbs = Urbs::default();
    let mut buffer = vec![0; 64 * 1024];
    while !phone.leaving {
        let read = connection.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        connection.write_all(&urbs.feed(&mut phone, &buffer[..read]))?;
    }
    // Closes it, as far as the iPhone's state holds it.
    connection.shutdown(Shutdown::Both)
}

struct Phone<'a> {
    state: &'a Mutex<State>,
    descriptors: Descriptors,
    leaving: bool,
    mux: Mux,
    networks: [Network; 2],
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
                (CARPLAY, 3, sharing.clone(), NETWORKS),
            ] {
                for (number, (endpoint_in, endpoint_out)) in (first..).step_by(2).zip(networks) {
                    functions.extend(network::interfaces(number, 0x80 | endpoint_in, endpoint_out));
                }
                configurations.push(configuration(value, first + 4, &functions));
            }
        }
        Descriptors::new(0x05ac, 0x12a8, configurations, SERIAL)
    }

    fn new(state: &'a Mutex<State>) -> Self {
        let carplay = lock(state).carplay;
        Self {
            state,
            descriptors: Self::descriptors(carplay),
            leaving: false,
            mux: Mux::default(),
            networks: SimulatedPhone::NEIGHBOURS.map(Network::new),
        }
    }
}

impl Device for Phone<'_> {
    fn control(&mut self, setup: Setup, _: &[u8]) -> Option<Vec<u8>> {
        let mut state = lock(self.state);
        match (setup.request_type, setup.request) {
            (0x80, 0x06) => self.descriptors.get(setup.value),
            // An empty report descriptor, and whatever else a HID driver asks for.
            (0x81, 0x06) => Some(vec![0; 4]),
            (0x21, _) => Some(Vec::new()),
            (0x00, 0x09) => {
                state.configured = setup.value as u8;
                Some(Vec::new())
            }
            // The reset of its port, and an interface's alternate setting.
            (0x23, 0x03) | (0x01, 0x0b) => Some(Vec::new()),
            // Its capabilities: CarPlay.
            (0xc0, CAPABILITIES) => Some(vec![1, 0, 0, 0]),
            (0x40, ROLE_SWITCH) => {
                state.role_switches += 1;
                Some(Vec::new())
            }
            _ if setup == CARPLAY_MODE => {
                state.carplay = !state.stays;
                state.back_at = Instant::now() + AWAY;
                state.arrivals += 1;
                self.leaving = true;
                Some(vec![0])
            }
            (0xa1, _) if state.configured == CARPLAY => network::control(setup),
            _ => None,
        }
    }

    fn receive(&mut self, endpoint: u8, data: Vec<u8>) {
        let mut state = lock(self.state);
        assert_eq!(state.configured, CARPLAY);
        match endpoint {
            MUX_OUT => self.mux.receive(&data, &mut state),
            endpoint => {
                let network = NETWORKS.iter().position(|&(_, out)| out == endpoint);
                let network = network.unwrap_or_else(|| panic!("data for endpoint {endpoint}"));
                state.frames[network].extend(self.networks[network].receive(&data));
            }
        }
    }

    fn send(&mut self, endpoint: u8) -> Option<Vec<u8>> {
        match endpoint {
            MUX_IN => self.mux.packets.pop_front(),
            endpoint => {
                let network = NETWORKS.iter().position(|&(network, _)| network == endpoint)?;
                self.networks[network].send()
            }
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
        self.received.extend_from_slice(data);
        while let Some(header) = self.received.get(..8) {
            let length = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
            if self.received.len() < length {
                return;
            }
            let packet: Vec<_> = self.received.drain(..length).collect();
            match packet[3] {
                // The version, sent back.
                0 => self.packets.push_back(packet),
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
            self.reply(host, 0x12, &[]);
        } else if !data.is_empty()
            && let Some(connection) = self.connections.get_mut(&host)
        {
            assert_eq!(sequence, connection.received, "nothing is lost on a cable");
            connection.received = sequence.wrapping_add(data.len() as u32);
            let State { trust, iap, .. } = state;
            let answer = connection.service.feed(data, trust, iap);
            let ends = connection.service.is_carkit && state.ends_service && !state.iap.is_empty();
            self.reply(host, if ends { 0x11 } else { 0x10 }, &answer);
        }
    }

    fn reply(&mut self, host: u16, flags: u8, data: &[u8]) {
        let connection = self.connections.get_mut(&host).expect("an open connection");
        let mut packet = [6, 36 + data.len() as u32, 0].map(u32::to_be_bytes).concat();
        packet.extend(self.sent.to_be_bytes());
        packet.extend([0; 2]);
        packet.extend(connection.port.to_be_bytes());
        packet.extend(host.to_be_bytes());
        packet.extend(connection.sent.to_be_bytes());
        packet.extend(connection.received.to_be_bytes());
        packet.extend([0x50, flags, 2, 0, 0, 0, 0, 0]);
        packet.extend_from_slice(data);
        self.sent = self.sent.wrapping_add(1);
        let counted = data.len() as u32 + u32::from(flags & 0x02 != 0);
        connection.sent = connection.sent.wrapping_add(counted);
        // As several transfers, as an iPhone sends what is longer than its buffers.
        self.packets.extend(packet.chunks(1000).map(<[u8]>::to_vec));
    }
}
