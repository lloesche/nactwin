//! A simulated head unit in its device role, at the guest's end of a gadget link.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use nac_link::gadget_link::{Frame, Splitter};
use nac_link::usbredir::Setup;

use super::urbs::{Device, Urbs};
use super::{Descriptors, bulk, configuration, interface, network};
use crate::host::lock;
use crate::ncm::unpack;

const SESSION: u32 = 1;
const IAP_IN: u8 = 1;
const IAP_OUT: u8 = 2;
const NETWORK_IN: u8 = 3;
const NETWORK_OUT: u8 = 4;

/// A simulated head unit that is a USB device as soon as a host is on its link.
pub struct SimulatedUnit {
    link: SocketAddr,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    configured: bool,
    host_again: bool,
    iap_out: VecDeque<Vec<u8>>,
    iap_in: Vec<u8>,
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

    /// Sends iAP2 bytes to the iPhone, as the firmware writes them.
    pub fn send_iap(&self, bytes: &[u8]) {
        lock(&self.state).iap_out.extend(bytes.chunks(512).map(<[u8]>::to_vec));
    }

    /// The iAP2 bytes that have come from the iPhone.
    pub fn received_iap(&self) -> Vec<u8> {
        lock(&self.state).iap_in.clone()
    }

    /// Sends an Ethernet frame.
    pub fn send_frame(&self, frame: &[u8]) {
        lock(&self.state).frames_out.push_back(network::pack(frame));
    }

    /// The Ethernet frames that have come.
    pub fn received_frames(&self) -> Vec<Vec<u8>> {
        lock(&self.state).frames_in.clone()
    }

    /// Takes the host role back, as the firmware does when it is done with the iPhone.
    pub fn become_host(&self) {
        lock(&self.state).host_again = true;
    }
}

fn serve(mut connection: TcpStream, state: &Mutex<State>) -> io::Result<()> {
    connection.write_all(&Frame::connected(SESSION))?;
    connection.set_read_timeout(Some(Duration::from_millis(5)))?;
    let mut gadget = Gadget::new(state);
    let (mut urbs, mut splitter) = (Urbs::default(), Splitter::default());
    let mut buffer = vec![0; 64 * 1024];
    while !lock(state).host_again {
        let replies = match connection.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => {
                let mut replies = Vec::new();
                for frame in splitter.push(&buffer[..read]).map_err(io::Error::other)? {
                    let Frame::Data { session: SESSION, bytes } = frame else {
                        panic!("the host sends the session's data only")
                    };
                    replies.extend(urbs.feed(&mut gadget, &bytes));
                }
                replies
            }
            Err(err)
                if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) =>
            {
                urbs.poll(&mut gadget)
            }
            Err(err) => return Err(err),
        };
        connection.write_all(&Frame::data(SESSION, &replies))?;
    }
    connection.write_all(&Frame::disconnected(SESSION))?;
    // The host closes the link then.
    connection.set_read_timeout(None)?;
    io::copy(&mut connection, &mut io::sink()).map(drop)
}

struct Gadget<'a> {
    state: &'a Mutex<State>,
    descriptors: Descriptors,
}

impl<'a> Gadget<'a> {
    fn new(state: &'a Mutex<State>) -> Self {
        let mut functions = network::interfaces(0, 0x80 | NETWORK_IN, NETWORK_OUT);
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
            (0x01, 0x0b) => Some(Vec::new()),
            (0xa1, _) => network::control(setup),
            _ => None,
        }
    }

    fn receive(&mut self, endpoint: u8, data: Vec<u8>) {
        let mut state = lock(self.state);
        match endpoint {
            IAP_OUT => {
                assert!(
                    !data.len().is_multiple_of(512),
                    "the firmware's read ends with a partial packet"
                );
                state.iap_in.extend(data);
            }
            NETWORK_OUT => {
                let frames = unpack(&data).expect("the bridge sends good blocks");
                state.frames_in.extend(frames.into_iter().map(<[u8]>::to_vec));
            }
            endpoint => panic!("data for endpoint {endpoint}"),
        }
    }

    fn send(&mut self, endpoint: u8) -> Option<Vec<u8>> {
        let mut state = lock(self.state);
        match endpoint {
            IAP_IN => state.iap_out.pop_front(),
            NETWORK_IN => state.frames_out.pop_front(),
            _ => None,
        }
    }
}
