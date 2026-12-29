//! A simulated head unit in its device role, at the guest's end of a gadget link.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use nac_link::gadget_link::{Frame, Splitter};
use nac_link::usbredir::Setup;

use super::urbs::{Device, Incoming, Urbs};
use super::{Descriptors, bulk, configuration, iap2, interface, network};
use crate::host::lock;
use crate::ncm::unpack;

const SESSION: u32 = 1;
const IAP_IN: u8 = 1;
const IAP_OUT: u8 = 2;
const NETWORK_IN: u8 = 3;
const NETWORK_OUT: u8 = 4;
const NETWORK_STATUS: u8 = 5;
/// The number the firmware gives as the USB interface for CarPlay.
const CARPLAY_INTERFACE: u8 = 1;
/// How long after its network has started it announces its CarPlay service, once. After that, it
/// answers questions for it.
const ANNOUNCES_AFTER: Duration = Duration::from_secs(1);

/// What a simulated head unit fails to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnitFault {
    /// Announcing its CarPlay service, and answering questions for it.
    Announcement,
    /// Accepting connections to it.
    Connection,
    /// Sending frames: its network's endpoint stalls.
    Network,
}

/// A simulated head unit that is a USB device as soon as a host is on its link.
pub struct SimulatedUnit {
    link: SocketAddr,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    configured: bool,
    network_is_up: bool,
    /// When it announces its CarPlay service.
    announces_at: Option<Instant>,
    fault: Option<UnitFault>,
    host_again: bool,
    iap_out: VecDeque<Vec<u8>>,
    iap_in: Vec<u8>,
    /// Its iAP2, once it speaks it.
    iap_side: Option<iap2::UnitSide>,
    frames_out: VecDeque<Vec<u8>>,
    frames_in: Vec<Vec<u8>>,
}

impl SimulatedUnit {
    pub fn start() -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let link = listener.local_addr()?;
        let state = Arc::new(Mutex::new(State::default()));
        let served = Arc::clone(&state);
        thread::spawn(move || {
            for connection in listener.incoming().flatten() {
                let _ = serve(connection, &served);
            }
        });
        Ok(Self { link, state })
    }

    pub fn link(&self) -> SocketAddr {
        self.link
    }

    /// Whether its host has configured it.
    pub fn is_configured(&self) -> bool {
        lock(&self.state).configured
    }

    /// Whether its host has started its network, which gives the interface its carrier.
    pub fn network_is_up(&self) -> bool {
        lock(&self.state).network_is_up
    }

    /// Sends iAP2 bytes to the iPhone, as the firmware writes them.
    pub fn send_iap(&self, bytes: &[u8]) {
        lock(&self.state).iap_out.extend(bytes.chunks(512).map(<[u8]>::to_vec));
    }

    /// Speaks iAP2 with this host and every later one, as the firmware does with an iPhone that is
    /// its USB host. Once it has logged on, its CarPlay service can be reached.
    pub fn identify(&self) {
        lock(&self.state).start_iap();
    }

    /// Has it fail in this way from now on, or not any more.
    pub fn set_fault(&self, fault: Option<UnitFault>) {
        lock(&self.state).fault = fault;
    }

    /// The identifiers of the iAP2 messages that have come from the iPhone.
    pub fn received_messages(&self) -> Vec<u16> {
        lock(&self.state).iap_side.as_ref().map(|side| side.received.clone()).unwrap_or_default()
    }

    /// The iAP2 bytes that have come from the iPhone.
    pub fn received_iap(&self) -> Vec<u8> {
        lock(&self.state).iap_in.clone()
    }

    /// Sends an Ethernet frame.
    pub fn send_frame(&self, frame: &[u8]) {
        lock(&self.state).frames_out.push_back(network::pack(frame));
    }

    /// Whether it has announced its CarPlay service, or would have if it could.
    pub fn has_announced(&self) -> bool {
        let state = lock(&self.state);
        state.network_is_up && state.announces_at.is_none()
    }

    /// Whether its host has taken all the frames it was given.
    pub fn has_sent_frames(&self) -> bool {
        lock(&self.state).frames_out.is_empty()
    }

    /// The Ethernet frames that have come.
    pub fn received_frames(&self) -> Vec<Vec<u8>> {
        lock(&self.state).frames_in.clone()
    }

    /// Ends the iPhone's connection to its CarPlay service.
    pub fn end_carplay(&self) {
        self.send_frame(&network::end_of_connection());
    }

    /// Takes the host role back, as the firmware does when it is done with the iPhone.
    pub fn become_host(&self) {
        lock(&self.state).host_again = true;
    }
}

impl State {
    fn start_iap(&mut self) {
        self.iap_side = Some(iap2::UnitSide::default());
        self.iap_out = [iap2::UnitSide::introduction()].into();
    }

    /// Announces its service if it is time.
    fn announce_in_time(&mut self) {
        if self.announces_at.take_if(|at| Instant::now() >= *at).is_some() {
            self.announce();
        }
    }

    /// Announces its service. Before the login, its firewall holds that back.
    fn announce(&mut self) {
        if self.iap_side.as_ref().is_some_and(iap2::UnitSide::is_logged_on)
            && self.fault != Some(UnitFault::Announcement)
        {
            self.frames_out.push_back(network::pack(&network::announcement(120)));
        }
    }
}

fn serve(mut connection: TcpStream, state: &Mutex<State>) -> io::Result<()> {
    connection.write_all(&Frame::connected(SESSION))?;
    let incoming = Incoming::new(&connection)?;
    {
        let mut state = lock(state);
        state.network_is_up = false;
        if state.iap_side.is_some() {
            state.start_iap();
        }
    }
    let mut gadget = Gadget::new(state);
    let (mut urbs, mut splitter) = (Urbs::default(), Splitter::default());
    while !lock(state).host_again {
        let Some(data) = incoming.next() else { return Ok(()) };
        let mut replies = urbs.poll(&mut gadget);
        for frame in splitter.push(&data).map_err(io::Error::other)? {
            let Frame::Data { session: SESSION, bytes } = frame else {
                panic!("the host sends the session's data only")
            };
            replies.extend(urbs.feed(&mut gadget, &bytes));
        }
        connection.write_all(&Frame::data(SESSION, &replies))?;
    }
    connection.write_all(&Frame::disconnected(SESSION))?;
    // The host closes the link then.
    while incoming.next().is_some() {}
    Ok(())
}

struct Gadget<'a> {
    state: &'a Mutex<State>,
    descriptors: Descriptors,
}

impl<'a> Gadget<'a> {
    fn new(state: &'a Mutex<State>) -> Self {
        let mut functions =
            network::interfaces(0, 0x80 | NETWORK_STATUS, 0x80 | NETWORK_IN, NETWORK_OUT);
        functions.push(interface(2, 0, 2, [0xff, 0xf0, 0]));
        functions.extend([bulk(0x80 | IAP_IN), bulk(IAP_OUT)]);
        let configurations = vec![configuration(1, 3, &functions)];
        Self { state, descriptors: Descriptors::new(0x15a2, 0x1234, configurations, "UNIT") }
    }
}

impl Device for Gadget<'_> {
    fn control(&mut self, setup: Setup, _: &[u8]) -> Option<Vec<u8>> {
        match (setup.request_type, setup.request) {
            (0x80, 0x06) => self.descriptors.get(setup.value),
            (0x00, 0x09) => {
                lock(self.state).configured = setup.value == 1;
                Some(Vec::new())
            }
            (0x01, 0x0b) => {
                let mut state = lock(self.state);
                state.network_is_up = setup.value != 0;
                state.announces_at = state.network_is_up.then(|| Instant::now() + ANNOUNCES_AFTER);
                Some(Vec::new())
            }
            (0xa1, _) => network::control(setup),
            _ => None,
        }
    }

    fn stalls(&self, endpoint: u8) -> bool {
        endpoint == 0x80 | NETWORK_IN && lock(self.state).fault == Some(UnitFault::Network)
    }

    fn receive(&mut self, endpoint: u8, data: Vec<u8>) {
        let mut state = lock(self.state);
        match endpoint {
            IAP_OUT => {
                assert!(
                    !data.len().is_multiple_of(512),
                    "the firmware's read ends with a partial packet"
                );
                let answer = state.iap_side.as_mut().map(|it| it.feed(&data, CARPLAY_INTERFACE));
                state.iap_out.extend(answer.filter(|answer| !answer.is_empty()));
                state.iap_in.extend(data);
            }
            NETWORK_OUT => {
                let frames = unpack(&data).expect("the bridge sends good blocks");
                for frame in frames {
                    // The firmware was only seen to answer questions for everybody.
                    if frame == network::query(false) && state.announces_at.is_none() {
                        state.announce();
                    }
                    let accepts = state.fault != Some(UnitFault::Connection);
                    let answer = accepts.then(|| network::accept(frame)).flatten();
                    state.frames_out.extend(answer.map(|frame| network::pack(&frame)));
                    state.frames_in.push(frame.to_vec());
                }
            }
            endpoint => panic!("data for endpoint {endpoint}"),
        }
    }

    fn send(&mut self, endpoint: u8) -> Option<Vec<u8>> {
        let mut state = lock(self.state);
        match endpoint {
            IAP_IN => state.iap_out.pop_front(),
            NETWORK_IN => {
                state.announce_in_time();
                state.frames_out.pop_front()
            }
            _ => None,
        }
    }
}
