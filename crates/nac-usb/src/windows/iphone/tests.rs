//! Setup, switch and bridge with a simulated iPhone on a pretended PC, whose settings for the iPhone
//! are in a scratch key of the user's.

mod recovery;

use std::collections::BTreeSet;
use std::io::Write;
use std::net::{Ipv4Addr, Shutdown, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;
use std::{env, fs, process, thread};

use nac_iphone::PairingStore;
use nac_iphone::sim::{Fault as PhoneFault, SimulatedPhone, SimulatedUnit, Transfer, UsbDevice};
use nac_link::usb_descriptor::{Configuration, parse_configuration};
use nac_link::usbip;
use nac_link::usbredir::{Setup, Speed};
use nac_link::{Deadline, Stop};

use super::super::bridge::testing::{connect_qemu, switch_roles};
use super::super::hub::{DESCRIPTOR_LEN, Device};
use super::phone::{MUX, NETWORKS};
use super::server::{Armed, Failure, Functions};
use super::settings::tests::Scratch;
use super::settings::{CARPLAY_CONFIGURATION, Settings};
use super::setup::Workbench;
use super::*;

/// The index of the simulated iPhone's first configuration with the multiplexor.
const MUX_INDEX: u32 = 2;
const LIMIT: Duration = Duration::from_secs(60);

/// How a step of the pretended PC fails.
#[derive(Clone, Copy, Debug)]
enum Fault {
    Error,
    Panic,
}

/// A PC with the iPhone. It selects a configuration as Windows does: the one its settings name when
/// the iPhone comes to the bus, and none if the iPhone doesn't have that one.
struct Pc {
    phone: SimulatedPhone,
    scratch: Scratch,
    settings: Settings,
    /// Which of the iPhone's arrivals the selected configuration is for, and its value.
    selected: Mutex<(u32, u8)>,
    ours: Mutex<BTreeSet<u8>>,
    steps: AtomicUsize,
    /// The step that fails, counted from 1.
    fault: Option<(usize, Fault)>,
    /// Its hub gets no descriptor from the iPhone.
    hub_is_silent: AtomicBool,
    /// Its hub answers nothing while Windows is set to select CarPlay's configuration.
    hub_hangs_in_switch: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Pc {
    fn new() -> Self {
        let scratch = Scratch::new();
        Self {
            phone: SimulatedPhone::plug_in().unwrap(),
            settings: scratch.settings(),
            scratch,
            selected: Mutex::default(),
            ours: Mutex::default(),
            steps: AtomicUsize::new(0),
            fault: None,
            hub_is_silent: AtomicBool::new(false),
            hub_hangs_in_switch: AtomicBool::new(false),
        }
    }

    fn set_up() -> Self {
        let pc = Self::new();
        assert_eq!(setup::set_up(&pc), Ok(Completion::Done));
        pc
    }

    fn step(&self) -> Result<(), String> {
        let step = self.steps.fetch_add(1, Ordering::SeqCst) + 1;
        match self.fault {
            Some((at, Fault::Error)) if at == step => Err("a pretended failure".into()),
            Some((at, Fault::Panic)) if at == step => panic!("a pretended bug"),
            _ => Ok(()),
        }
    }

    fn configuration(&self) -> Option<Configuration> {
        let value = self.device()?.configuration;
        let index = u16::from(value.checked_sub(1)?);
        Some(parse_configuration(&self.phone.descriptor(0x0200 | index)?.0).unwrap())
    }
}

impl Handset for Pc {
    fn identity(&self) -> String {
        self.phone.server().to_string()
    }

    fn on_bus(&self) -> io::Result<Option<Device>> {
        while self.hub_hangs_in_switch.load(Ordering::SeqCst)
            && self.scratch.index() != Some(MUX_INDEX)
        {
            thread::sleep(Duration::from_millis(10));
        }
        let Some((descriptor, arrival)) = self.phone.descriptor(0x0100) else { return Ok(None) };
        let descriptor: [u8; DESCRIPTOR_LEN] = descriptor.try_into().expect("a device descriptor");
        let mut selected = lock(&self.selected);
        if selected.0 != arrival {
            let index = self.scratch.index().unwrap_or(0) as u8;
            let has_it = index < descriptor[DESCRIPTOR_LEN - 1];
            *selected = (arrival, if has_it { index + 1 } else { 0 });
        }
        Ok(Some(Device { descriptor, configuration: selected.1, speed: Speed::High }))
    }

    fn descriptor(&self, value: u16, _: u16, length: u16) -> io::Result<Vec<u8>> {
        if self.hub_is_silent.load(Ordering::SeqCst) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let (mut descriptor, _) = self.phone.descriptor(value).ok_or(io::ErrorKind::NotFound)?;
        descriptor.truncate(length.into());
        Ok(descriptor)
    }

    fn open(&self) -> Result<Box<dyn Functions>, String> {
        let configuration = self.configuration().ok_or("it isn't started")?;
        let networks = NETWORKS.iter().filter(|_| configuration.value == CARPLAY_CONFIGURATION);
        for number in [MUX].iter().chain(networks) {
            let is_there = configuration.interfaces.contains_key(&(*number, 0));
            if !is_there || !lock(&self.ours).contains(number) {
                return Err(format!("interface {number} isn't offered"));
            }
        }
        let connect = || {
            let mut connection = TcpStream::connect(self.phone.server())?;
            let id = usbip::import(&mut connection, SimulatedPhone::BUS_ID)
                .map_err(io::Error::other)?
                .devid();
            let device = UsbDevice::new(connection.try_clone()?, connection.try_clone()?, id)?;
            // Closes the connection if the next step fails.
            let phone = OpenPhone { device, connection };
            phone.device.set_configuration(configuration.value).map_err(io::Error::other)?;
            Ok::<_, io::Error>(phone)
        };
        Ok(Box::new(connect().map_err(|err| err.to_string())?))
    }

    fn arm(&self) -> io::Result<Armed> {
        Ok(Box::new(self.settings.arm()?))
    }

    fn disarm(&self) -> io::Result<()> {
        self.settings.disarm().map(drop)
    }
}

impl Workbench for Pc {
    fn phone(&self) -> &dyn Handset {
        self
    }

    fn settings(&self) -> &Settings {
        &self.settings
    }

    fn mux_index(&self) -> Result<u32, String> {
        self.step().map(|()| MUX_INDEX)
    }

    fn restart(&self) -> Result<(), String> {
        self.phone.replug();
        self.step()?;
        let is_started = self.device().is_some_and(|device| device.configuration != 0);
        if is_started { Ok(()) } else { Err("the iPhone didn't come back".into()) }
    }

    fn settle(&self) {}

    fn give_winusb(&self, interface: u8) -> Result<(), String> {
        let configuration = self.configuration().ok_or("it isn't started")?;
        let is_there = configuration.interfaces.contains_key(&(interface, 0));
        assert!(is_there, "interface {interface} isn't there");
        lock(&self.ours).insert(interface);
        self.step()
    }

    fn take_winusb(&self, interface: u8) -> Result<(), String> {
        self.step()?;
        lock(&self.ours).remove(&interface);
        Ok(())
    }

    fn pause(&self) {
        thread::sleep(Duration::from_millis(10));
    }
}

/// The simulated iPhone through its own USB/IP server, in place of WinUSB.
struct OpenPhone {
    device: UsbDevice,
    connection: TcpStream,
}

impl Drop for OpenPhone {
    fn drop(&mut self) {
        let _ = self.connection.shutdown(Shutdown::Both);
    }
}

fn failure(err: nac_iphone::UsbError) -> Failure {
    match err {
        nac_iphone::UsbError::Stalled => Failure::Stalled,
        nac_iphone::UsbError::Gone => Failure::Gone,
        _ => Failure::Other,
    }
}

fn wait(transfer: &Transfer, stop: &Stop) -> Result<Vec<u8>, Failure> {
    while !stop.is_stopped() {
        if let Some(data) = transfer.wait(Duration::from_millis(50)).map_err(failure)? {
            return Ok(data);
        }
    }
    Err(Failure::Other)
}

impl Functions for OpenPhone {
    fn control(
        &self,
        setup: Setup,
        data: &[u8],
        deadline: Deadline<'_>,
    ) -> Result<Vec<u8>, Failure> {
        let answer = self.device.start_control(setup, data.to_vec());
        while deadline.check().is_ok() {
            if let Some(data) = answer.wait(Duration::from_millis(20)).map_err(failure)? {
                return Ok(data);
            }
        }
        Err(Failure::NoAnswer)
    }

    fn set_interface(&self, interface: u8, alternate: u8) -> Result<(), Failure> {
        // As Windows' call, which ends when the iPhone answers or is gone.
        let (value, index) = (alternate.into(), interface.into());
        let setup = Setup { request_type: 1, request: 0x0b, value, index, length: 0 };
        let answer = self.device.start_control(setup, Vec::new());
        answer.wait(LIMIT).map_err(failure)?.map(drop).ok_or(Failure::Other)
    }

    fn read(&self, endpoint: u8, length: usize, stop: &Stop) -> Result<Vec<u8>, Failure> {
        wait(&self.device.read(endpoint, length as u32), stop)
    }

    fn write(&self, endpoint: u8, data: &[u8], stop: &Stop) -> Result<(), Failure> {
        wait(&self.device.write(endpoint, data.to_vec()), stop).map(drop)
    }
}

fn all_interfaces() -> BTreeSet<u8> {
    [MUX].into_iter().chain(NETWORKS).collect()
}

#[test]
fn an_iphone_is_set_up_and_the_setup_undone() {
    let pc = Pc::new();
    let before = pc.scratch.content();
    assert_eq!(setup::set_up(&pc), Ok(Completion::Done));
    assert_eq!(pc.settings.state().unwrap(), State::Ready);
    assert_eq!((pc.scratch.index(), &*lock(&pc.ours)), (Some(MUX_INDEX), &all_interfaces()));
    assert!(pc.open().is_ok(), "ready to be attached, in its ordinary mode");

    assert_eq!(setup::undo(&pc), Ok(Completion::Done));
    assert_eq!(pc.settings.state().unwrap(), State::NotSetUp);
    assert_eq!(pc.scratch.content(), before);
    assert!(lock(&pc.ours).is_empty());
}

#[test]
fn a_setup_that_fails_anywhere_leaves_nothing_behind() {
    let steps = Pc::set_up().steps.into_inner();
    // The last step, the restart after a complete setup, may fail: the user replugs the iPhone.
    for step in 1..steps {
        for fault in [Fault::Error, Fault::Panic] {
            let pc = Pc { fault: Some((step, fault)), ..Pc::new() };
            let before = pc.scratch.content();
            let result = setup::set_up(&pc);
            assert!(result.is_err(), "step {step}, {fault:?}: {result:?}");
            assert_eq!(pc.scratch.content(), before, "step {step}, {fault:?}");
            assert_eq!(pc.settings.state().unwrap(), State::NotSetUp);
            assert!(lock(&pc.ours).is_empty());
        }
    }
    let pc = Pc { fault: Some((steps, Fault::Error)), ..Pc::new() };
    assert_eq!(setup::set_up(&pc), Ok(Completion::Replug));
    assert_eq!(pc.settings.state().unwrap(), State::Ready);
}

#[test]
fn an_undoing_that_fails_can_be_tried_again() {
    let pc = Pc::set_up();
    let next = pc.steps.load(Ordering::SeqCst) + 2;
    let mut pc = Pc { fault: Some((next, Fault::Error)), ..pc };
    let arrivals = pc.phone.arrivals();
    let reason = setup::undo(&pc).unwrap_err();
    assert!(reason.contains("plug it in again and press \"Undo CarPlay setup\""), "{reason}");
    assert_eq!(pc.phone.arrivals(), arrivals + 1, "restarted all the same");
    assert_eq!(pc.settings.state().unwrap(), State::Unfinished);
    assert_eq!(setup::set_up(&pc), Err("an earlier setup has to be undone first".into()));
    pc.fault = None;
    assert_eq!(setup::undo(&pc), Ok(Completion::Done));
    assert_eq!(pc.settings.state().unwrap(), State::NotSetUp);
}

#[test]
fn a_pc_that_doesnt_let_its_access_list_be_changed_is_left_as_it_was() {
    let pc = Pc::new();
    pc.scratch.lock_access();
    let before = pc.scratch.content();
    let reason = setup::set_up(&pc).unwrap_err();
    assert!(!reason.contains("Not everything"), "{reason}");
    assert_eq!(pc.scratch.content(), before);
    assert_eq!(pc.settings.state().unwrap(), State::NotSetUp);
}

#[test]
fn a_setup_that_was_killed_can_be_undone() {
    let pc = Pc::new();
    let before = pc.scratch.content();
    pc.settings.apply(MUX_INDEX).unwrap();
    lock(&pc.ours).insert(MUX);
    std::mem::forget(pc.settings.arm().unwrap());
    assert_eq!(pc.settings.state().unwrap(), State::Unfinished);
    // The app's next start, and the user's click.
    assert!(pc.settings.disarm().unwrap());
    assert_eq!(setup::undo(&pc), Ok(Completion::Done));
    assert_eq!(pc.scratch.content(), before);
}

#[test]
fn an_iphone_that_doesnt_switch_leaves_windows_choice_as_it_was() {
    let pc = Pc::new();
    pc.phone.set_fault(Some(PhoneFault::Mode));
    let before = pc.scratch.content();
    let refusal = setup::set_up(&pc).unwrap_err();
    assert!(refusal.contains("in CarPlay mode"), "{refusal}");
    assert_eq!(pc.scratch.content(), before);
}

#[test]
fn without_a_result_the_settings_tell_how_it_ended() {
    let done = |task, state| match unknown_end(task, state) {
        ActionOutcome::DoneWithNote(_) => true,
        ActionOutcome::Failed(reason) => {
            assert!(reason.to_lowercase().contains("plug it in again"), "{reason}");
            let may_be_changed = state != Some(State::NotSetUp);
            assert_eq!(reason.contains(UNDO_LABEL), may_be_changed, "{reason}");
            false
        }
        outcome => panic!("{outcome:?}"),
    };
    let states = [Some(State::NotSetUp), Some(State::Unfinished), Some(State::Ready), None];
    assert_eq!(states.map(|state| done(Task::SetUp, state)), [false, false, true, false]);
    assert_eq!(states.map(|state| done(Task::Undo, state)), [true, false, false, false]);
}

/// Waits until `done`; panics if the endpoint ends before, or it takes too long.
fn wait_for(endpoint: &IphoneEndpoint, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        let status = endpoint.status();
        assert!(!status.has_ended(), "the endpoint ended before the {what}: {status:?}");
        assert!(Instant::now() < deadline, "no {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

/// How the endpoint ends.
fn end_of(endpoint: &IphoneEndpoint) -> BridgeStatus {
    let deadline = Instant::now() + LIMIT;
    loop {
        let status = endpoint.status();
        if status.has_ended() {
            return status;
        }
        assert!(Instant::now() < deadline, "the endpoint goes on");
        thread::sleep(Duration::from_millis(10));
    }
}

/// A folder for pairings, deleted at the end.
struct Pairings(std::path::PathBuf);

impl Pairings {
    fn new(name: &str) -> Self {
        Self(env::temp_dir().join(format!("nac-usb-{name}-{}", process::id())))
    }

    /// The same with a pairing with `phone`, whose keys all tests share: making them takes long.
    fn with(phone: &SimulatedPhone, name: &str) -> Self {
        let pairings = Self::new(name);
        phone.pair(&PairingStore::new(&pairings.0)).unwrap();
        pairings
    }
}

impl Drop for Pairings {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn start(pc: &Arc<Pc>, gadget: SocketAddr, pairings: &Pairings) -> IphoneEndpoint {
    let carplay = CarPlay { gadget, pairings: pairings.0.clone() };
    let phone: Arc<dyn Handset> = Arc::clone(pc) as _;
    IphoneEndpoint::start(phone, &carplay, ROLE_SWITCH_LIMIT, &AtomicBool::new(false)).unwrap()
}

#[test]
fn an_iphone_that_is_set_up_is_bridged_to_the_unit() {
    let pc = Arc::new(Pc::set_up());
    let pairings = Pairings::with(&pc.phone, "bridged");
    let arrivals = pc.phone.arrivals();
    // Each time it is asked for its CarPlay mode, the second time while it still is in it.
    for attach in 1..=2 {
        let unit = SimulatedUnit::start().unwrap();
        let mut endpoint = start(&pc, unit.link(), &pairings);
        let mut qemu = connect_qemu(endpoint.listen_addr());
        switch_roles(&mut qemu);
        unit.identify();
        wait_for(&endpoint, "connection", || endpoint.status() == BridgeStatus::Attached);
        assert_eq!(pc.scratch.index(), Some(MUX_INDEX), "put back as soon as it was used");
        assert_eq!(pc.phone.arrivals(), arrivals + attach);
        endpoint.stop();
    }
    assert_eq!(pc.phone.role_switches(), 0);
}

#[test]
fn an_unplugged_iphone_is_reported_as_that() {
    let pc = Arc::new(Pc::set_up());
    let pairings = Pairings::with(&pc.phone, "unplugged");
    let unit = SimulatedUnit::start().unwrap();
    let endpoint = start(&pc, unit.link(), &pairings);
    let mut qemu = connect_qemu(endpoint.listen_addr());
    pc.phone.unplug();
    assert!(matches!(end_of(&endpoint), BridgeStatus::Unplugged(_)));
    drop(endpoint);

    pc.phone.replug();
    let endpoint = start(&pc, unit.link(), &pairings);
    qemu = {
        drop(qemu);
        connect_qemu(endpoint.listen_addr())
    };
    switch_roles(&mut qemu);
    unit.identify();
    wait_for(&endpoint, "connection", || endpoint.status() == BridgeStatus::Attached);
    pc.phone.unplug();
    assert!(matches!(end_of(&endpoint), BridgeStatus::Unplugged(_)));
}

#[test]
fn detaching_an_iphone_on_its_way_puts_windows_choice_back() {
    let pc = Arc::new(Pc::set_up());
    let pairings = Pairings::with(&pc.phone, "detached");
    let unit = SimulatedUnit::start().unwrap();
    let mut endpoint = start(&pc, unit.link(), &pairings);
    let mut qemu = connect_qemu(endpoint.listen_addr());
    let arrivals = pc.phone.arrivals();
    switch_roles(&mut qemu);
    wait_for(&endpoint, "request for CarPlay mode", || pc.phone.arrivals() > arrivals);
    endpoint.stop();
    assert_eq!(pc.scratch.index(), Some(MUX_INDEX));
}

#[test]
fn a_hub_that_hangs_during_the_switch_doesnt_keep_windows_choice_from_being_put_back() {
    let pc = Arc::new(Pc::set_up());
    let pairings = Pairings::with(&pc.phone, "hub-hangs");
    pc.hub_hangs_in_switch.store(true, Ordering::SeqCst);
    let unit = SimulatedUnit::start().unwrap();
    let mut endpoint = start(&pc, unit.link(), &pairings);
    let mut qemu = connect_qemu(endpoint.listen_addr());
    switch_roles(&mut qemu);
    wait_for(&endpoint, "switch", || pc.scratch.index() != Some(MUX_INDEX));
    endpoint.stop();
    assert_eq!(pc.scratch.index(), Some(MUX_INDEX));
}

#[test]
fn why_an_iphone_doesnt_get_into_carplay_mode_reaches_the_user() {
    let pc = Arc::new(Pc::set_up());
    let pairings = Pairings::with(&pc.phone, "refused");
    pc.phone.set_fault(Some(PhoneFault::Mode));
    let unit = SimulatedUnit::start().unwrap();
    let endpoint = start(&pc, unit.link(), &pairings);
    let mut qemu = connect_qemu(endpoint.listen_addr());
    switch_roles(&mut qemu);
    let BridgeStatus::Interrupted(reason) = end_of(&endpoint) else { panic!("it isn't unplugged") };
    assert!(reason.contains("in CarPlay mode"), "{reason}");
    assert_eq!(pc.scratch.index(), Some(MUX_INDEX));
}

/// Asks the server for the iPhone. The connection's reads and writes end after [`LIMIT`].
fn import(server: &PhoneServer, id: &str) -> Result<TcpStream, usbip::ClientError> {
    let mut client = TcpStream::connect(server.address()).unwrap();
    client.set_read_timeout(Some(LIMIT)).unwrap();
    client.set_write_timeout(Some(LIMIT)).unwrap();
    usbip::import(&mut client, id).map(|_| client)
}

#[test]
fn only_a_client_with_the_servers_token_gets_the_iphone() {
    let phone: Arc<dyn Handset> = Arc::new(Pc::set_up());
    let server = PhoneServer::start(Arc::clone(&phone)).unwrap();
    let other = PhoneServer::start(phone).unwrap();
    for id in ["6-3", SimulatedPhone::BUS_ID, other.token()] {
        let refusal = import(&server, id).unwrap_err();
        let refused = usbip::UsbIpError::ImportRefused(usbip::NO_DEVICE);
        assert!(matches!(refusal, usbip::ClientError::Protocol(err) if err == refused));
    }
    import(&server, server.token()).unwrap();
}

/// Asks for descriptors without reading them, until the server ends the conversation. Counts the
/// requests in `taken`, by the hundred.
fn flood(mut client: TcpStream, taken: &AtomicUsize) {
    let setup = Setup { request_type: 0x80, request: 6, value: 0x0202, index: 0, length: 255 };
    let request = usbip::encode_cmd_submit(&usbip::CmdSubmit {
        seqnum: 1,
        devid: 0,
        direction: usbip::Direction::In,
        endpoint: 0,
        transfer_flags: 0,
        transfer_buffer_length: 255,
        interval: 0,
        setup: setup.to_wire(),
        data: Vec::new(),
    });
    let requests = request.unwrap().repeat(100);
    while client.write_all(&requests).is_ok() {
        taken.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn a_client_that_doesnt_read_is_given_up() {
    let server = PhoneServer::start(Arc::new(Pc::set_up())).unwrap();
    let started = Instant::now();
    flood(import(&server, server.token()).unwrap(), &AtomicUsize::new(0));
    assert!(started.elapsed() < LIMIT, "the server ended it, not the client's own timeout");
    // The iPhone is free for the next.
    import(&server, server.token()).unwrap();
}

#[test]
fn a_client_that_doesnt_read_doesnt_keep_the_server_from_stopping() {
    let mut server = PhoneServer::start(Arc::new(Pc::set_up())).unwrap();
    let client = import(&server, server.token()).unwrap();
    let taken = AtomicUsize::new(0);
    thread::scope(|scope| {
        scope.spawn(|| flood(client, &taken));
        // Until nothing more fits into the connection.
        let mut before = usize::MAX;
        while std::mem::replace(&mut before, taken.load(Ordering::SeqCst)) != before {
            thread::sleep(Duration::from_millis(200));
        }
        let stopping = Instant::now();
        server.stop();
        assert!(stopping.elapsed() < Duration::from_secs(10));
    });
}

/// With the firmware's own software: run it against a booted machine, its QMP and gadget ports in
/// `NAC_QMP_PORT` and `NAC_GADGET_PORT` (see docs/usb.md).
#[test]
#[ignore = "needs a booted machine"]
fn a_booted_unit_switches_roles_with_an_iphone() {
    let port = |name: &str| {
        let port = env::var(name).unwrap_or_else(|_| panic!("{name} isn't set"));
        SocketAddr::from((Ipv4Addr::LOCALHOST, port.parse().unwrap()))
    };
    let (pc, pairings) = (Arc::new(Pc::set_up()), Pairings::new("booted"));
    let mut endpoint = start(&pc, port("NAC_GADGET_PORT"), &pairings);
    let limit = || nac_link::Deadline::after(Duration::from_secs(10));
    let mut qmp = nac_emu::qmp::Qmp::connect(port("NAC_QMP_PORT"), limit()).unwrap();
    qmp.attach_usb_redir("simulated-iphone", endpoint.listen_addr(), limit()).unwrap();
    // The firmware's first iAP2 bytes are the last step: they pass its gadget, the bridge and the
    // iPhone's usbmux.
    wait_for(&endpoint, "iAP2 of the firmware", || !pc.phone.received_iap().is_empty());
    assert_eq!(pc.phone.received_iap()[..2], [0xff, 0x55]);
    // Left on for a look at the machine.
    let look = env::var("NAC_LOOK_SECONDS").ok().and_then(|text| text.parse().ok());
    thread::sleep(Duration::from_secs(look.unwrap_or(0)));
    endpoint.stop();
    qmp.detach_usb_redir("simulated-iphone", limit()).unwrap();
}
