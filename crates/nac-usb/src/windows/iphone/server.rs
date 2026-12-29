//! A USB/IP server for one iPhone that Windows' own drivers have.
//!
//! What uses an attached device, the passthrough to the unit and the bridge for CarPlay, takes it
//! from a USB/IP server. `usbipd-win` is one, but it restarts the port, with which an iPhone forgets
//! its CarPlay mode, and its driver can't take an iPhone in that mode. This one never touches the
//! port. It hands the iPhone to one client at a time, and only to one that knows the server's token:
//! any program on the PC can connect to a loopback port.
//!
//! - **Before CarPlay mode**, the unit only looks at the iPhone and asks what it can do. The
//!   iPhone's descriptors come from its hub, and requests to the iPhone itself go to it. Its
//!   functions belong to Windows: the configuration the unit sets is noted and no more, and its
//!   endpoints never have data.
//! - **The request for CarPlay mode** is sent while Windows is set to select the configuration with
//!   CarPlay's functions when the iPhone comes back ([`Switch`]).
//! - **In CarPlay mode**, all of that configuration's functions CarPlay needs are the client's.
//!
//! What the iPhone has to answer has a time limit. An iPhone that lets it pass isn't in a state to go
//! on from: the conversation ends, with the reason in [`PhoneServer::failure`], and the next one
//! starts afresh.

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle, Scope};
use std::time::{Duration, Instant};

use nac_iphone::{CARPLAY_MODE, Error, ROLE_SWITCH};
use nac_link::usbip::server::{
    Command, encode_import, encode_refusal, encode_ret_submit, encode_ret_unlink, read_command,
    read_import,
};
use nac_link::usbip::{CmdSubmit, DEVICE_ERROR, Direction, ImportedDevice, NO_DEVICE};
use nac_link::usbredir::Setup;
use nac_link::{Deadline, Stop};

use super::super::hub::Device;
use super::settings::CARPLAY_CONFIGURATION;

/// How many configurations an iPhone has outside its CarPlay mode.
pub(super) const ORDINARY_CONFIGURATIONS: u8 = 4;

const GET_DESCRIPTOR: u8 = 0x06;
/// The type and number of the request for an alternate setting.
const SET_INTERFACE: (u8, u8) = (0x01, 0x0b);
const DEVICE_DESCRIPTOR: u16 = 0x0100;
const CONFIGURATION_DESCRIPTOR: u8 = 0x02;

/// How long the iPhone may take to answer a request. Less than its clients wait.
const ANSWER_LIMIT: Duration = Duration::from_secs(3);
/// How long the iPhone may take to leave after the request (usually a second, but six were seen), one
/// that has refused it, and to be back with a configuration.
const LEAVE_TIMEOUT: Duration = Duration::from_secs(10);
const REFUSED_TIMEOUT: Duration = Duration::from_secs(1);
const RETURN_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a client may take to say which device it wants.
const REQUEST_TIMEOUT: Duration = Duration::from_millis(500);
/// How long a client may leave a reply unread, once no more fits into the connection.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const ACCEPT_INTERVAL: Duration = Duration::from_millis(25);
/// How often the server looks whether the iPhone is still there, and how often it has to be missing
/// without having been seen in between.
const WATCH_INTERVAL: Duration = Duration::from_millis(100);
const WATCH_MISSES: u32 = 2;
/// How long the end of the server waits for what is under way. That ends as soon as it is told to, but
/// for a call of Windows' that waits for the iPhone.
const STOP_LIMIT: Duration = Duration::from_secs(2);
const FOREVER: Duration = Duration::from_secs(100 * 365 * 24 * 60 * 60);

const STALLED: i32 = -32;
const GONE: i32 = -19;
const CANCELLED: i32 = -104;
const FAILED: i32 = -71;
const NOT_ANSWERED: i32 = -110;

/// Why the iPhone didn't do what it was asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    /// It refused.
    Stalled,
    /// It has left the bus.
    Gone,
    /// It didn't answer in time, or before the request was cancelled.
    NoAnswer,
    Other,
}

impl Failure {
    /// As USB/IP says it.
    fn status(self) -> i32 {
        match self {
            Self::Stalled => STALLED,
            Self::Gone => GONE,
            Self::NoAnswer => NOT_ANSWERED,
            Self::Other => FAILED,
        }
    }
}

/// Has Windows select its ordinary configuration again when it is dropped.
pub(super) type Armed = Box<dyn Send>;

/// An iPhone on one of the PC's ports.
pub(super) trait Handset: Send + Sync {
    /// What tells it from other iPhones. It may contain the serial number, so it is only there to be
    /// compared.
    fn identity(&self) -> String;
    /// The iPhone as it is on the bus now, `None` if it isn't there. An error is its hub's, which
    /// may be busy for a moment, and says nothing about the iPhone.
    fn on_bus(&self) -> io::Result<Option<Device>>;
    /// The same for a caller to whom an iPhone its hub says nothing about is as good as none.
    fn device(&self) -> Option<Device> {
        self.on_bus().ok().flatten()
    }
    /// A descriptor, as `GET_DESCRIPTOR` has it. An error of kind `TimedOut` says that the iPhone
    /// doesn't answer.
    fn descriptor(&self, value: u16, index: u16, length: u16) -> io::Result<Vec<u8>>;
    /// Opens the functions Windows' present configuration has for us, or says why it can't.
    fn open(&self) -> Result<Box<dyn Functions>, String>;
    /// Has Windows select CarPlay's configuration when the iPhone comes back.
    fn arm(&self) -> io::Result<Armed>;
    /// Has Windows select its ordinary configuration, if it is armed. The guard may still be there.
    fn disarm(&self) -> io::Result<()>;
}

/// The iPhone's functions, open. The transfers end when `stop` is set.
pub(super) trait Functions: Send + Sync {
    /// Ends at `deadline` at the latest.
    fn control(
        &self,
        setup: Setup,
        data: &[u8],
        deadline: Deadline<'_>,
    ) -> Result<Vec<u8>, Failure>;
    /// Has no limit of its own: see [`PhoneServer::stop`].
    fn set_interface(&self, interface: u8, alternate: u8) -> Result<(), Failure>;
    fn read(&self, endpoint: u8, length: usize, stop: &Stop) -> Result<Vec<u8>, Failure>;
    fn write(&self, endpoint: u8, data: &[u8], stop: &Stop) -> Result<(), Failure>;
}

/// An iPhone on its way into CarPlay mode. While this lives, Windows is set to select CarPlay's
/// configuration, so it has to be dropped as soon as [`Self::outcome`] is known.
pub(super) struct Switch {
    _armed: Armed,
    since: Instant,
    /// The iPhone when it was asked.
    before: Device,
    /// Whether it refused the request.
    is_refused: bool,
    has_left: bool,
}

/// Whether Windows has CarPlay's configuration selected. That the iPhone has it isn't enough: it
/// keeps it when Windows takes it back and selects another.
fn is_in_carplay_mode(device: &Device) -> bool {
    device.configuration == CARPLAY_CONFIGURATION
}

impl Switch {
    /// Sends the request to the iPhone, which is as `before`. `stop` ends the wait for its answer.
    pub fn request(
        phone: &dyn Handset,
        functions: &dyn Functions,
        before: Device,
        stop: &Stop,
    ) -> io::Result<Self> {
        let _armed = phone.arm()?;
        let since = Instant::now();
        let deadline = Deadline::after(LEAVE_TIMEOUT).with_stop(stop);
        let answer = functions.control(CARPLAY_MODE, &[], deadline);
        log::info!("iPhone: asked for its CarPlay mode, its answer: {answer:?}");
        // It may be gone before its answer is through, which can look like a refusal: whether it
        // leaves is what counts.
        let is_refused = answer == Err(Failure::Stalled);
        Ok(Self { _armed, since, before, is_refused, has_left: false })
    }

    /// Waits until the iPhone has left, or `stop` is set. The error is that it stays.
    fn wait_until_left(&mut self, phone: &dyn Handset, stop: &Stop) -> Result<(), Failure> {
        while !self.has_left && !stop.is_stopped() {
            if let Some(Err(_)) = self.outcome(phone) {
                return Err(if self.is_refused { Failure::Stalled } else { Failure::NoAnswer });
            }
            thread::sleep(ACCEPT_INTERVAL);
        }
        Ok(())
    }

    /// `None` while the iPhone is on its way.
    pub fn outcome(&mut self, phone: &dyn Handset) -> Option<Result<(), String>> {
        let failure = |text: &str| Some(Err(text.to_owned()));
        match phone.on_bus() {
            Ok(Some(device)) => {
                let count = device.configurations();
                // Without that, its number of configurations doesn't change; it may have been away
                // between two looks.
                let is_ready = is_in_carplay_mode(&device);
                self.has_left |= count != self.before.configurations()
                    || is_ready && !is_in_carplay_mode(&self.before);
                if is_ready && self.has_left {
                    log::info!(
                        "iPhone: in its CarPlay mode after {} ms",
                        self.since.elapsed().as_millis()
                    );
                    return Some(Ok(()));
                }
                // Back without that mode may only be a moment on its way: the time decides.
                let elapsed = self.since.elapsed();
                if !self.has_left && self.is_refused && elapsed >= REFUSED_TIMEOUT {
                    return failure(&Error::ModeRefused.to_string());
                }
                if !self.has_left && elapsed >= LEAVE_TIMEOUT {
                    return failure("the iPhone didn't react to the request for CarPlay mode");
                }
            }
            Ok(None) => self.has_left = true,
            // It may be there or not: the next look tells.
            Err(err) => log::debug!("iPhone: its hub can't be asked: {err}"),
        }
        if self.since.elapsed() < RETURN_TIMEOUT {
            return None;
        }
        failure("the iPhone didn't come back in CarPlay mode")
    }
}

/// The servers that were left to end by themselves ([`PhoneServer::stop`]), with their iPhones'
/// identities.
static LEFT_BEHIND: Mutex<Vec<(String, JoinHandle<()>)>> = Mutex::new(Vec::new());

/// The server, on a loopback port of its own. Dropping it ends its client's conversation, and puts
/// Windows' choice of the configuration back if the iPhone is on its way.
pub(super) struct PhoneServer {
    phone: Arc<dyn Handset>,
    address: SocketAddr,
    token: String,
    stop: Stop,
    failure: Arc<Mutex<Option<String>>>,
    worker: Option<JoinHandle<()>>,
}

impl PhoneServer {
    /// Serves `phone` under a token made for this server. Windows doesn't open an iPhone that an
    /// earlier server still waits for.
    pub fn start(phone: Arc<dyn Handset>) -> io::Result<Self> {
        let identity = phone.identity();
        let mut left_behind = LEFT_BEHIND.lock().unwrap_or_else(PoisonError::into_inner);
        left_behind.retain(|(_, worker)| !worker.is_finished());
        if left_behind.iter().any(|(held, _)| *held == identity) {
            return Err(io::Error::other(
                "the iPhone keeps Windows waiting: unplug it and plug it in again",
            ));
        }
        drop(left_behind);
        let token = random_token()?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let (stop, failure) = (Stop::new(), Arc::default());
        let worker = Worker {
            phone: Arc::clone(&phone),
            token: token.clone(),
            stop: stop.clone(),
            failure: Arc::clone(&failure),
        };
        let worker = thread::Builder::new()
            .name("iphone-server".into())
            .spawn(move || worker.run(&listener))?;
        Ok(Self { phone, address, token, stop, failure, worker: Some(worker) })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// What a client has to give for the iPhone's bus id. It belongs in no log or message.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Why the last client that asked for the iPhone didn't get it, if that is known.
    pub fn failure(&self) -> Option<String> {
        self.failure.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Ends the server. If the iPhone keeps Windows from finishing a call, the server's threads are
    /// left to end when it does: neither a Detach nor the app's end waits for an iPhone. Windows'
    /// choice of the configuration is put back here then, as the app may end before they do.
    pub fn stop(&mut self) {
        self.stop.stop();
        let Some(worker) = self.worker.take() else { return };
        let deadline = Deadline::after(STOP_LIMIT);
        while !worker.is_finished() {
            if deadline.sleep(ACCEPT_INTERVAL).is_err() {
                log::warn!("iPhone: Windows still waits for it, its server ends later");
                if let Err(err) = self.phone.disarm() {
                    log::error!("iPhone: Windows' choice of its configuration: {err}");
                }
                let mut left_behind = LEFT_BEHIND.lock().unwrap_or_else(PoisonError::into_inner);
                return left_behind.push((self.phone.identity(), worker));
            }
        }
        let _ = worker.join();
    }
}

impl Drop for PhoneServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 120 random bits as text, which fits into the 31 bytes USB/IP has for a bus id.
fn random_token() -> io::Result<String> {
    let mut random = [0; 15];
    getrandom::fill(&mut random).map_err(io::Error::other)?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

struct Worker {
    phone: Arc<dyn Handset>,
    token: String,
    stop: Stop,
    failure: Arc<Mutex<Option<String>>>,
}

impl Worker {
    fn run(&self, listener: &TcpListener) {
        let mut switch: Option<Switch> = None;
        let mut has_failed = false;
        while !self.stop.is_stopped() {
            if let Some(outcome) = switch.as_mut().and_then(|switch| switch.outcome(&*self.phone)) {
                // Before anything else can fail.
                switch = None;
                self.set_failure(outcome.err());
            }
            match listener.accept() {
                Ok((connection, _)) => match self.serve(connection, switch.is_some()) {
                    Ok(None) => {}
                    Ok(started) => switch = started,
                    Err(err) => log::debug!("iPhone: its client's conversation: {err}"),
                },
                Err(err) => {
                    let fails = err.kind() != io::ErrorKind::WouldBlock;
                    // Once, not for each try.
                    if !std::mem::replace(&mut has_failed, fails) && fails {
                        log::warn!("iPhone: accepting a client: {err}");
                    }
                    thread::sleep(ACCEPT_INTERVAL);
                }
            }
        }
    }

    fn set_failure(&self, failure: Option<String>) {
        if let Some(failure) = &failure {
            log::warn!("iPhone: {failure}");
        }
        *self.failure.lock().unwrap_or_else(PoisonError::into_inner) = failure;
    }

    /// Serves a client until its connection ends or the iPhone is gone. Returns the switch to
    /// CarPlay mode if that is why.
    fn serve(&self, mut connection: TcpStream, is_switching: bool) -> io::Result<Option<Switch>> {
        connection.set_nonblocking(false)?;
        connection.set_nodelay(true)?;
        connection.set_write_timeout(Some(WRITE_TIMEOUT))?;
        let deadline = Deadline::after(REQUEST_TIMEOUT).with_stop(&self.stop);
        let is_ours = read_import(&mut deadline.io(&mut connection))? == self.token;
        let on_bus = if is_ours && !is_switching { self.phone.on_bus() } else { Ok(None) };
        let opened = match on_bus {
            Ok(None) => {
                connection.write_all(&encode_refusal(NO_DEVICE))?;
                return Ok(None);
            }
            Ok(Some(device)) => self.phone.open().map(|functions| (device, functions)),
            Err(err) => Err(format!("its hub can't be asked: {err}")),
        };
        let (device, functions) = match opened {
            Ok(opened) => opened,
            Err(reason) => {
                // Windows may still be busy with it: the client asks again.
                log::debug!("iPhone: not ready: {reason}");
                // Why it didn't get into its CarPlay mode says more.
                let mut failure = self.failure.lock().unwrap_or_else(PoisonError::into_inner);
                failure.get_or_insert(reason);
                connection.write_all(&encode_refusal(DEVICE_ERROR))?;
                return Ok(None);
            }
        };
        self.set_failure(None);
        let conversation = Conversation {
            phone: &*self.phone,
            functions,
            device,
            closing: Stop::new(),
            connection: &connection,
            writer: Mutex::new(connection.try_clone()?),
            give_up: &|reason| self.set_failure(Some(reason)),
        };
        let imported = conversation.import(&self.token);
        conversation.send(&encode_import(&imported))?;
        let switch = conversation.run(&self.stop);
        match switch {
            Ok(switch) => Ok(switch),
            Err(Ended::Connection(err)) => Err(err),
            Err(Ended::NotSwitched(err)) => {
                self.set_failure(Some(format!(
                    "Windows' choice of the iPhone's configuration can't be changed: {err}"
                )));
                Ok(None)
            }
        }
    }
}

/// Why a conversation ended.
enum Ended {
    Connection(io::Error),
    /// The iPhone wasn't even asked for its CarPlay mode.
    NotSwitched(io::Error),
}

impl From<io::Error> for Ended {
    fn from(err: io::Error) -> Self {
        Self::Connection(err)
    }
}

/// The iPhone in one client's hands.
struct Conversation<'a> {
    phone: &'a dyn Handset,
    functions: Box<dyn Functions>,
    /// The iPhone as it was taken. It has to leave to become another.
    device: Device,
    /// Ends the requests and transfers under way.
    closing: Stop,
    connection: &'a TcpStream,
    writer: Mutex<TcpStream>,
    /// Takes why the iPhone is no use any more, before the client learns that it is gone.
    give_up: &'a (dyn Fn(String) + Sync),
}

/// Closes the conversation at the end of its scope, however that comes.
struct CloseOnDrop<'a>(&'a Conversation<'a>);

impl Drop for CloseOnDrop<'_> {
    fn drop(&mut self) {
        self.0.close();
    }
}

impl Conversation<'_> {
    /// Ends it, with whatever is under way.
    fn close(&self) {
        self.closing.stop();
        let _ = self.connection.shutdown(Shutdown::Both);
    }

    fn in_carplay_mode(&self) -> bool {
        is_in_carplay_mode(&self.device)
    }

    /// How many configurations the client learns of. CarPlay's are only of use while Windows has
    /// selected the one with everything; otherwise the client has to ask for them.
    fn offered(&self) -> u8 {
        let count = self.device.configurations();
        if self.in_carplay_mode() { count } else { count.min(ORDINARY_CONFIGURATIONS) }
    }

    fn import(&self, bus_id: &str) -> ImportedDevice {
        let Device { descriptor, configuration, speed } = self.device;
        let word = |at: usize| u16::from_le_bytes([descriptor[at], descriptor[at + 1]]);
        ImportedDevice {
            bus_id: bus_id.to_owned(),
            busnum: 1,
            devnum: 1,
            speed,
            vendor_id: word(8),
            product_id: word(10),
            device_version: word(12),
            class: descriptor[4],
            subclass: descriptor[5],
            protocol: descriptor[6],
            configuration,
            num_configurations: self.offered(),
        }
    }

    fn run(&self, stop: &Stop) -> Result<Option<Switch>, Ended> {
        thread::scope(|scope| {
            let _close = CloseOnDrop(self);
            scope.spawn(|| self.watch(stop));
            let always = Deadline::after(FOREVER).with_stop(stop);
            let mut reader = always.io(self.connection.try_clone()?);
            let mut client = Client {
                configuration: self.device.configuration,
                waiting: HashSet::new(),
                endpoints: HashMap::new(),
            };
            loop {
                let request = match read_command(&mut reader)? {
                    Command::Submit(request) => request,
                    Command::Unlink(unlink) => {
                        // What an endpoint has under way ends by itself.
                        let waited = client.waiting.remove(&unlink.unlink_seqnum);
                        let status = if waited { CANCELLED } else { 0 };
                        self.send(&encode_ret_unlink(unlink.seqnum, status))?;
                        continue;
                    }
                };
                if request.endpoint != 0 {
                    self.transfer(scope, &mut client, request)?;
                    continue;
                }
                let setup = Setup::from_wire(request.setup);
                if setup == CARPLAY_MODE {
                    let mut switch =
                        Switch::request(self.phone, &*self.functions, self.device, &self.closing)
                            .map_err(Ended::NotSwitched)?;
                    let left = switch.wait_until_left(self.phone, &self.closing);
                    if let Err(stays) = left {
                        // The client goes on with it as it is, or gives it up.
                        drop(switch);
                        self.answer(&request, Err(stays))?;
                        continue;
                    }
                    // The client may be gone; the iPhone is on its way all the same.
                    let _ = self.answer(&request, Ok(vec![0]));
                    return Ok(Some(switch));
                }
                match self.answer_for_iphone(&mut client, setup) {
                    Some(answer) => self.answer(&request, answer)?,
                    None => self.queue(scope, &mut client, 0, request)?,
                }
            }
        })
    }

    /// Closes the connection when the iPhone leaves the bus or the server is stopped.
    fn watch(&self, stop: &Stop) {
        let mut missed = 0;
        while !self.closing.is_stopped() {
            missed = match self.phone.on_bus() {
                Ok(Some(_)) => 0,
                Ok(None) => missed + 1,
                Err(_) => missed,
            };
            if stop.is_stopped() || missed >= WATCH_MISSES {
                return self.close();
            }
            thread::sleep(WATCH_INTERVAL);
        }
    }

    fn send(&self, reply: &[u8]) -> io::Result<()> {
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let sent = writer.write_all(reply);
        if sent.is_err() {
            // A part of the reply may be through, so nothing can follow it.
            self.close();
        }
        sent
    }

    fn answer(&self, request: &CmdSubmit, answer: Result<Vec<u8>, Failure>) -> io::Result<()> {
        let wanted = request.transfer_buffer_length as usize;
        let reply = match answer {
            Ok(mut data) if request.direction == Direction::In => {
                data.truncate(wanted);
                encode_ret_submit(request.seqnum, 0, data.len(), &data)
            }
            Ok(_) => encode_ret_submit(request.seqnum, 0, wanted, &[]),
            Err(failure) => encode_ret_submit(request.seqnum, failure.status(), 0, &[]),
        };
        self.send(&reply)
    }

    /// Whether the client uses the configuration whose functions are ours.
    fn is_live(&self, client: &Client) -> bool {
        self.in_carplay_mode() && client.configuration == CARPLAY_CONFIGURATION
    }

    /// The answer to a control request that isn't put to the iPhone; `None` for one that is.
    fn answer_for_iphone(
        &self,
        client: &mut Client,
        setup: Setup,
    ) -> Option<Result<Vec<u8>, Failure>> {
        Some(match (setup.request_type, setup.request) {
            (0x80, GET_DESCRIPTOR) => return self.known_descriptor(setup),
            // The status of the device, an interface or an endpoint: nothing special.
            (0x80..=0x82, 0x00) => Ok(vec![0, 0]),
            (0x80, 0x08) => Ok(vec![client.configuration]),
            (0x00, 0x09) => {
                client.configuration = setup.value.to_le_bytes()[0];
                Ok(Vec::new())
            }
            SET_INTERFACE if self.is_live(client) => return None,
            // A reset of the port, which would cost the iPhone its CarPlay mode, and an alternate
            // setting of an interface that is Windows'.
            (0x23, 0x03) | SET_INTERFACE => Ok(Vec::new()),
            (0x81, 0x0a) => Ok(vec![0]),
            // To the iPhone itself.
            (0xc0 | 0x40, request) if request != ROLE_SWITCH => return None,
            // To one of its interfaces.
            (0xa1 | 0x21 | 0xc1 | 0x41, _) if self.is_live(client) => return None,
            // What a driver asks an iPod's controls when it starts: an empty report descriptor, and
            // settings that change nothing.
            (0x81, GET_DESCRIPTOR) => Ok(vec![0; 4]),
            (0x21, _) => Ok(Vec::new()),
            _ => Err(Failure::Stalled),
        })
    }

    /// The answer to a request for a descriptor, if the iPhone needn't be asked.
    fn known_descriptor(&self, setup: Setup) -> Option<Result<Vec<u8>, Failure>> {
        let [index, kind] = setup.value.to_le_bytes();
        if setup.value == DEVICE_DESCRIPTOR {
            let mut descriptor = self.device.descriptor.to_vec();
            descriptor[17] = self.offered();
            descriptor.truncate(setup.length.into());
            return Some(Ok(descriptor));
        }
        let is_hidden = kind == CONFIGURATION_DESCRIPTOR && index >= self.offered();
        is_hidden.then_some(Err(Failure::Stalled))
    }

    /// Puts a control request to the iPhone.
    fn ask(&self, setup: Setup, data: &[u8]) -> Result<Vec<u8>, Failure> {
        match (setup.request_type, setup.request) {
            (0x80, GET_DESCRIPTOR) => {
                let descriptor = self.phone.descriptor(setup.value, setup.index, setup.length);
                descriptor.map_err(|err| match err.kind() {
                    io::ErrorKind::TimedOut => Failure::NoAnswer,
                    _ => Failure::Stalled,
                })
            }
            SET_INTERFACE => {
                let [interface, alternate] = [setup.index, setup.value].map(|word| word as u8);
                self.functions.set_interface(interface, alternate).map(|()| Vec::new())
            }
            _ => {
                let deadline = Deadline::after(ANSWER_LIMIT).with_stop(&self.closing);
                self.functions.control(setup, data, deadline)
            }
        }
    }

    /// Takes a transfer with an endpoint.
    fn transfer<'scope>(
        &'scope self,
        scope: &'scope Scope<'scope, '_>,
        client: &mut Client,
        request: CmdSubmit,
    ) -> io::Result<()> {
        if !self.is_live(client) {
            if request.direction == Direction::Out {
                return self.answer(&request, Err(Failure::Stalled));
            }
            // Nothing ever comes; the client cancels it.
            client.waiting.insert(request.seqnum);
            return Ok(());
        }
        let endpoint = request.endpoint | if request.direction == Direction::In { 0x80 } else { 0 };
        self.queue(scope, client, endpoint, request)
    }

    /// Has a request carried out after the earlier ones of its endpoint, by a thread of the
    /// endpoint's own: whoever takes the client's requests in never waits for the iPhone.
    fn queue<'scope>(
        &'scope self,
        scope: &'scope Scope<'scope, '_>,
        client: &mut Client,
        endpoint: u8,
        request: CmdSubmit,
    ) -> io::Result<()> {
        let requests = client.endpoints.entry(endpoint).or_insert_with(|| {
            let (sender, requests) = mpsc::channel();
            scope.spawn(move || self.carry_out(endpoint, &requests));
            sender
        });
        // Its thread only ends before the conversation if the connection has.
        requests.send(request).map_err(|_| io::ErrorKind::BrokenPipe.into())
    }

    fn carry_out(&self, endpoint: u8, requests: &Receiver<CmdSubmit>) {
        for request in requests {
            if self.closing.is_stopped() {
                return;
            }
            let length = request.transfer_buffer_length as usize;
            let setup = Setup::from_wire(request.setup);
            let answer = match endpoint {
                0 => self.ask(setup, &request.data),
                0x80.. => self.functions.read(endpoint, length, &self.closing),
                _ => self
                    .functions
                    .write(endpoint, &request.data, &self.closing)
                    .map(|()| Vec::new()),
            };
            if self.closing.is_stopped() {
                return;
            }
            if answer == Err(Failure::NoAnswer) {
                let (kind, number) = (setup.request_type, setup.request);
                (self.give_up)(format!(
                    "the iPhone didn't answer the request {kind:#04x}/{number:#04x}"
                ));
                return self.close();
            }
            if self.answer(&request, answer).is_err() {
                return;
            }
        }
    }
}

/// What a client has set and asked for.
struct Client {
    configuration: u8,
    /// The reads of endpoints that are Windows', by sequence number.
    waiting: HashSet<u32>,
    endpoints: HashMap<u8, Sender<CmdSubmit>>,
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use nac_link::usbredir::Speed;

    use super::super::super::hub::DESCRIPTOR_LEN;
    use super::*;

    /// An iPhone that is found as scripted, one look after the other.
    struct Scripted(Mutex<VecDeque<io::Result<Option<Device>>>>);

    impl Handset for Scripted {
        fn identity(&self) -> String {
            unreachable!()
        }

        fn on_bus(&self) -> io::Result<Option<Device>> {
            self.0.lock().unwrap().pop_front().expect("no further look")
        }

        fn descriptor(&self, _: u16, _: u16, _: u16) -> io::Result<Vec<u8>> {
            unreachable!()
        }

        fn open(&self) -> Result<Box<dyn Functions>, String> {
            unreachable!()
        }

        fn arm(&self) -> io::Result<Armed> {
            Ok(Box::new(()))
        }

        fn disarm(&self) -> io::Result<()> {
            unreachable!()
        }
    }

    /// Takes the request.
    struct Willing;

    impl Functions for Willing {
        fn control(&self, setup: Setup, _: &[u8], _: Deadline<'_>) -> Result<Vec<u8>, Failure> {
            assert_eq!(setup, CARPLAY_MODE);
            Ok(vec![0])
        }

        fn set_interface(&self, _: u8, _: u8) -> Result<(), Failure> {
            unreachable!()
        }

        fn read(&self, _: u8, _: usize, _: &Stop) -> Result<Vec<u8>, Failure> {
            unreachable!()
        }

        fn write(&self, _: u8, _: &[u8], _: &Stop) -> Result<(), Failure> {
            unreachable!()
        }
    }

    /// On the bus with so many configurations, this one selected.
    fn there(configurations: u8, configuration: u8) -> io::Result<Option<Device>> {
        let mut descriptor = [0; DESCRIPTOR_LEN];
        descriptor[DESCRIPTOR_LEN - 1] = configurations;
        Ok(Some(Device { descriptor, configuration, speed: Speed::High }))
    }

    fn away() -> io::Result<Option<Device>> {
        Ok(None)
    }

    fn busy() -> io::Result<Option<Device>> {
        Err(io::Error::other("the hub is busy"))
    }

    /// The outcome at each look after the request, which is made at the first, `age` ago.
    fn outcomes(
        looks: impl IntoIterator<Item = io::Result<Option<Device>>>,
        age: Duration,
    ) -> Vec<Option<Result<(), String>>> {
        let phone = Scripted(Mutex::new(looks.into_iter().collect()));
        let before = phone.device().unwrap();
        let mut switch = Switch::request(&phone, &Willing, before, &Stop::new()).unwrap();
        switch.since -= age;
        let looks = phone.0.lock().unwrap().len();
        (0..looks).map(|_| switch.outcome(&phone)).collect()
    }

    #[test]
    fn the_switch_has_worked_once_the_iphone_is_back_with_carplays_configuration() {
        let looks = [there(4, 3), there(4, 3), away(), there(6, 0), there(6, 6)];
        assert_eq!(outcomes(looks, Duration::ZERO), [None, None, None, Some(Ok(()))]);
        // It was away between two looks.
        assert_eq!(outcomes([there(4, 3), there(6, 6)], Duration::ZERO), [Some(Ok(()))]);
        // So it was with as many configurations as before.
        assert_eq!(outcomes([there(6, 1), there(6, 6)], Duration::ZERO), [Some(Ok(()))]);
        // It was in that mode already, and has to come back all the same.
        let looks = [there(6, 6), there(6, 6), away(), there(6, 6)];
        assert_eq!(outcomes(looks, Duration::ZERO), [None, None, Some(Ok(()))]);
    }

    #[test]
    fn another_configuration_is_no_success() {
        // As an iPhone that Windows took back in its CarPlay mode has it: it hasn't left yet.
        let looks = [there(6, 1), there(6, 1), away(), there(6, 1), there(6, 6)];
        assert_eq!(outcomes(looks, Duration::ZERO), [None, None, None, Some(Ok(()))]);
        let stays = outcomes([there(6, 1), there(6, 1)], LEAVE_TIMEOUT);
        assert!(matches!(&stays[..], [Some(Err(reason))] if reason.contains("didn't react")));
        let comes_back = outcomes([there(4, 3), away(), there(6, 1)], RETURN_TIMEOUT);
        assert!(matches!(&comes_back[1], Some(Err(reason)) if reason.contains("didn't come back")));
    }

    #[test]
    fn a_hub_that_is_busy_says_nothing_about_the_iphone() {
        // Not that it has left: it would have come back without its CarPlay mode then.
        let looks = [there(4, 3), busy(), there(4, 3), away(), busy(), there(6, 6)];
        assert_eq!(outcomes(looks, Duration::ZERO), [None, None, None, None, Some(Ok(()))]);
        // Nor that it doesn't react.
        assert_eq!(outcomes([there(4, 3), busy()], LEAVE_TIMEOUT), [None]);
        // It looks like before for a moment on its way.
        let looks = [there(4, 3), away(), there(4, 0), away(), there(6, 0), there(6, 6)];
        assert_eq!(outcomes(looks, Duration::ZERO), [None, None, None, None, Some(Ok(()))]);
        let for_good = outcomes([there(4, 3), busy()], RETURN_TIMEOUT);
        assert!(matches!(for_good[..], [Some(Err(_))]));
    }
}
