//! The part of the setup and its undoing that needs an administrator: nactwin started once more for
//! that alone, after the user has agreed to Windows' prompt.
//!
//! The app gives it the iPhone's place on the bus and a digest of its instance id, by which it knows
//! that the iPhone there is still the one the user has chosen. The id itself contains the serial
//! number and would be seen in lists of processes. It tells the app how it goes over a loopback
//! connection, a line for each message, so that the app's log has all of it and nothing is written
//! to the disk with an administrator's rights.
//!
//! It goes on when the app is closed or has given up waiting, and only one runs at a time on the PC
//! ([`is_running`]).

use std::io::{self, BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use nac_link::{Deadline, Stop};
use sha2::{Digest, Sha256};

use super::super::device::is_valid_bus_id;
use super::super::devnode::{DevNode, Property};
use super::super::elevated::{ElevatedOutcome, load_only_system_dlls, run_elevated};
use super::driver;
use super::exclusive::Exclusive;
use super::phone::{Iphone, MUX, NETWORKS};
use super::server::{Handset, ORDINARY_CONFIGURATIONS};
use super::settings::Settings;
use super::setup::{self, Completion, Workbench};

/// The first arguments that make nactwin do this instead of starting as an app.
const SET_UP: &str = "iphone-carplay-setup";
const UNDO: &str = "iphone-carplay-undo";

/// The last line: how it ended.
const DONE: &str = "done";
const REPLUG: &str = "replug";
const FAILED: &str = "failed ";
const MESSAGE: &str = "message ";

/// What the elevated process has while it runs.
const RUNNING: &str = r"Global\nactwin-iphone-carplay-setup";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(50);

/// How long the iPhone may take to leave, and to be back and started, when its port is restarted.
const LEAVE_TIMEOUT: Duration = Duration::from_secs(3);
const RETURN_TIMEOUT: Duration = Duration::from_secs(20);
/// Windows is done with the iPhone's interfaces when it has left them alone for this long.
const QUIET: Duration = Duration::from_secs(3);
const SETTLE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long an interface may take to be offered once it has its driver.
const OFFER_TIMEOUT: Duration = Duration::from_secs(8);
/// The longest the iPhone's switch into CarPlay mode takes, with some room.
const SWITCH_TIME: Duration = Duration::from_secs(20);
/// What Windows is given to install a driver for an interface, or to forget one. That can't be
/// interrupted, and Windows sets no limit of its own that could be relied on.
const DRIVER_TIME: Duration = Duration::from_secs(60);

/// How long the app waits for the elevated process: as long as the longest way through it takes, a
/// setup that fails at its end and is undone.
const TIMEOUT: Duration = {
    let restart = LEAVE_TIMEOUT.as_secs() + RETURN_TIMEOUT.as_secs() + SETTLE_TIMEOUT.as_secs();
    let interfaces = 1 + NETWORKS.len() as u64;
    let give = interfaces * (DRIVER_TIME.as_secs() + OFFER_TIMEOUT.as_secs());
    let switch = SWITCH_TIME.as_secs() + SETTLE_TIMEOUT.as_secs();
    let set_up = restart + give + switch;
    let undo = interfaces * DRIVER_TIME.as_secs() + restart;
    Duration::from_secs(set_up + undo)
};
/// How long the last lines of a process that has ended may take to be read.
const LAST_LINES: Duration = Duration::from_secs(2);

/// What to do with administrator rights.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Task {
    SetUp,
    Undo,
}

impl Task {
    fn argument(self) -> &'static str {
        match self {
            Self::SetUp => SET_UP,
            Self::Undo => UNDO,
        }
    }
}

/// How it went, for the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Ended(Completion),
    /// The user declined the prompt; nothing was changed.
    Declined,
    Failed(String),
    /// It was started and hasn't said how it ended, or is still running.
    Unknown,
}

/// Whether an elevated process of any user's app is at work on an iPhone.
pub(super) fn is_running() -> bool {
    Exclusive::is_taken(RUNNING)
}

/// Shows Windows' prompt and has `task` done for the iPhone at `bus_id`. Returns soon after
/// `shutdown` is set.
pub(super) fn run(task: Task, bus_id: &str, shutdown: &AtomicBool) -> Outcome {
    let started = (|| {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        Ok::<_, io::Error>((std::env::current_exe()?, listener.local_addr()?.port(), listener))
    })();
    let (program, port, listener) = match started {
        Ok(started) => started,
        Err(err) => return Outcome::Failed(err.to_string()),
    };
    if !is_valid_bus_id(bus_id) {
        return Outcome::Failed("the iPhone has no valid bus id".into());
    }
    let iphone = match find(bus_id) {
        Ok(iphone) => iphone,
        Err(reason) => return Outcome::Failed(reason),
    };
    let digest = digest(iphone.instance_id(), port);
    let parameters = format!("{} {bus_id} {digest} {port}", task.argument());
    watch(&listener, || run_elevated(program.as_os_str(), &parameters, TIMEOUT, shutdown))
}

/// Has `launch` run the elevated process to its end, while its messages go into the app's log.
fn watch(listener: &TcpListener, launch: impl FnOnce() -> ElevatedOutcome) -> Outcome {
    let is_over = Stop::new();
    thread::scope(|scope| {
        let report = scope.spawn(|| follow(listener, &is_over));
        let ended = launch();
        if matches!(ended, ElevatedOutcome::Exited(_)) {
            wait_until(LAST_LINES, || report.is_finished());
        }
        is_over.stop();
        let report = report.join().unwrap_or_default();
        match (report, ended) {
            (_, ElevatedOutcome::Cancelled) => Outcome::Declined,
            (_, ElevatedOutcome::Failed(err)) => Outcome::Failed(err),
            (Some(outcome), _) => outcome,
            (None, ElevatedOutcome::Exited(code)) => {
                log::warn!("setup: it ended without a result (exit code {code})");
                Outcome::Unknown
            }
            (None, ElevatedOutcome::Unknown(reason)) => {
                log::warn!("setup: no result: {reason}");
                Outcome::Unknown
            }
        }
    })
}

/// Puts the elevated process's messages into the app's log, until it ends or `is_over` is set.
/// Returns the result it has reported by then.
fn follow(listener: &TcpListener, is_over: &Stop) -> Option<Outcome> {
    let connection = loop {
        match listener.accept() {
            Ok((connection, _)) => break connection,
            Err(_) if is_over.is_stopped() => return None,
            Err(_) => thread::sleep(POLL),
        }
    };
    connection.set_nonblocking(false).ok()?;
    let connection = Deadline::after(TIMEOUT).with_stop(is_over).io(connection);
    // The connection ends with the process.
    let lines = BufReader::new(connection).lines().map_while(Result::ok);
    let mut outcome = None;
    for line in lines {
        match parse_report(&line) {
            Report::Message(text) => log::info!("setup: {text}"),
            Report::Outcome(found) => outcome = Some(found),
        }
    }
    outcome
}

#[derive(Debug, PartialEq, Eq)]
enum Report {
    Message(String),
    Outcome(Outcome),
}

fn parse_report(line: &str) -> Report {
    if let Some(reason) = line.strip_prefix(FAILED) {
        return Report::Outcome(Outcome::Failed(reason.to_owned()));
    }
    match line {
        DONE => Report::Outcome(Outcome::Ended(Completion::Done)),
        REPLUG => Report::Outcome(Outcome::Ended(Completion::Replug)),
        line => Report::Message(line.strip_prefix(MESSAGE).unwrap_or(line).to_owned()),
    }
}

/// The line that reports how it ended.
fn result_line(result: &Result<Completion, String>) -> String {
    match result {
        Ok(Completion::Done) => DONE.to_owned(),
        Ok(Completion::Replug) => REPLUG.to_owned(),
        Err(reason) => format!("{FAILED}{}", reason.replace(['\r', '\n'], " ")),
    }
}

/// The iPhone at `bus_id`.
fn find(bus_id: &str) -> Result<Iphone, String> {
    let iphone = Iphone::at(bus_id).map_err(|err| err.to_string())?;
    iphone.ok_or_else(|| "the iPhone isn't plugged in any more; plug it in and try again".into())
}

/// What tells the elevated process which iPhone is meant. `port`, another one each time, is in it so
/// that the iPhone can't be recognized by it from one time to the next.
fn digest(instance_id: &str, port: u16) -> String {
    let digest = Sha256::digest(format!("{port} {}", instance_id.to_ascii_uppercase()));
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The elevated process: does what `arguments` say, if they are those [`run`] gives.
pub(super) fn main(arguments: &[String]) -> Option<ExitCode> {
    let (first, rest) = arguments.split_first()?;
    let task = [Task::SetUp, Task::Undo].into_iter().find(|task| task.argument() == first)?;
    let [bus_id, chosen, port] = rest else { return Some(ExitCode::from(2)) };
    let Ok(port) = port.parse() else { return Some(ExitCode::from(2)) };
    let connected = load_only_system_dlls().and_then(|()| {
        let app = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        TcpStream::connect_timeout(&app, CONNECT_TIMEOUT)
    });
    // Nobody to tell how it goes: nothing is changed.
    let Ok(app) = connected else { return Some(ExitCode::from(2)) };
    let result = app.try_clone().map_err(|err| err.to_string()).and_then(|messages| {
        if log::set_boxed_logger(Box::new(Messages(Mutex::new(messages)))).is_ok() {
            log::set_max_level(log::LevelFilter::Info);
        }
        perform(task, bus_id, |iphone| digest(iphone.instance_id(), port) == *chosen)
    });
    let mut app = app;
    let _ = writeln!(app, "{}", result_line(&result));
    Some(if result.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// The log of the elevated process: lines to the app. An app that is gone doesn't end the work.
struct Messages(Mutex<TcpStream>);

impl log::Log for Messages {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Info
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            let text = record.args().to_string().replace(['\r', '\n'], " ");
            let mut app = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = writeln!(app, "{MESSAGE}{text}");
        }
    }

    fn flush(&self) {}
}

fn perform(
    task: Task,
    bus_id: &str,
    is_chosen: impl Fn(&Iphone) -> bool,
) -> Result<Completion, String> {
    // Until this is over, not only for as long as the app waits.
    let running = Exclusive::take(RUNNING).map_err(|err| err.to_string())?;
    let _running = running.ok_or("another setup or its undoing is still running")?;
    let iphone = find(bus_id)?;
    if !is_chosen(&iphone) {
        return Err("another iPhone is plugged in there now, and was left as it is".into());
    }
    let bench = Administrator { settings: iphone.settings(), iphone };
    match task {
        Task::SetUp => setup::set_up(&bench),
        Task::Undo => setup::undo(&bench),
    }
}

/// The iPhone in the hands of an administrator.
struct Administrator {
    iphone: Iphone,
    settings: Settings,
}

/// Looks again and again until `done`; whether that was before `timeout`.
fn wait_until(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(POLL);
    }
    true
}

impl Administrator {
    /// Whether an interface with this number is the kind of interface the setup is for.
    fn is_expected(interface: u8, node: DevNode) -> bool {
        let expected = match interface {
            MUX => r"USB\Class_ff&SubClass_fe&Prot_02",
            // A network's control interface, then its data interface.
            number if number % 2 == 1 => r"USB\Class_02&SubClass_0d&Prot_00",
            _ => r"USB\Class_0a&SubClass_00&Prot_01",
        };
        let ids = node.strings(Property::CompatibleIds).unwrap_or_default();
        ids.iter().any(|id| id.eq_ignore_ascii_case(expected))
    }

    fn is_in_ordinary_mode(&self) -> bool {
        self.iphone.is_started()
            && self.iphone.device().is_some_and(|device| {
                device.configuration != 0 && device.configurations() <= ORDINARY_CONFIGURATIONS
            })
    }

    /// Whether Windows hasn't come to all interfaces of the selected configuration yet.
    fn is_busy(&self) -> bool {
        let Ok(Some(selected)) = self.iphone.selected() else { return true };
        let has = |number: u8| selected.interfaces.contains_key(&(number, 0));
        [MUX].into_iter().chain(NETWORKS).filter(|&number| has(number)).any(|number| {
            let node = self.iphone.interface_id(number).and_then(|id| DevNode::present(&id));
            node.map_or(true, DevNode::is_being_set_up)
        })
    }
}

impl Workbench for Administrator {
    fn phone(&self) -> &dyn Handset {
        &self.iphone
    }

    fn settings(&self) -> &Settings {
        &self.settings
    }

    fn mux_index(&self) -> Result<u32, String> {
        let configurations = self.iphone.configurations().map_err(|err| err.to_string())?;
        let index = configurations.iter().position(|configuration| {
            configuration.interfaces.get(&(MUX, 0)).is_some_and(|interface| {
                (interface.class, interface.subclass, interface.protocol)
                    == nac_iphone::MUX_INTERFACE
            })
        });
        index.map(|index| index as u32).ok_or_else(|| "it isn't an iPhone nactwin knows".into())
    }

    fn restart(&self) -> Result<(), String> {
        let restarted = self.iphone.port().and_then(|port| port.cycle());
        restarted.map_err(|err| format!("Windows didn't restart the iPhone's port: {err}"))?;
        // It may be back before anyone has seen it gone.
        wait_until(LEAVE_TIMEOUT, || matches!(self.iphone.on_bus(), Ok(None)));
        if !wait_until(RETURN_TIMEOUT, || self.is_in_ordinary_mode()) {
            return Err("the iPhone didn't come back by itself".into());
        }
        self.settle();
        Ok(())
    }

    fn settle(&self) {
        let mut quiet_since = Instant::now();
        wait_until(SETTLE_TIMEOUT, || {
            if self.is_busy() {
                quiet_since = Instant::now();
            }
            quiet_since.elapsed() >= QUIET
        });
    }

    fn give_winusb(&self, interface: u8) -> Result<(), String> {
        let give = || {
            let id = self.iphone.interface_id(interface)?;
            // An interface of another kind is left alone.
            if !Self::is_expected(interface, DevNode::present(&id)?) {
                return Err(io::Error::other("it is another kind of interface than expected"));
            }
            self.iphone.make_ours(interface)?;
            driver::install_winusb(&id)?;
            if wait_until(OFFER_TIMEOUT, || self.iphone.offers(interface)) {
                Ok(())
            } else {
                Err(io::Error::other("it has the driver, but Windows doesn't offer it"))
            }
        };
        give().map_err(|err| format!("no WinUSB driver for the interface {interface}: {err}"))?;
        log::info!("iPhone: interface {interface} has Windows' WinUSB driver");
        Ok(())
    }

    fn take_winusb(&self, interface: u8) -> Result<(), String> {
        let take = || {
            let id = self.iphone.interface_id(interface)?;
            if !self.iphone.is_ours(interface)? {
                return Ok(());
            }
            driver::forget(&id)?;
            if self.iphone.is_ours(interface)? {
                return Err(io::Error::other("Windows still has our choice of its driver"));
            }
            log::info!("iPhone: Windows chooses the driver of interface {interface} again");
            Ok(())
        };
        match take() {
            // It was never there.
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result.map_err(|err| err.to_string()),
        }
    }

    fn pause(&self) {
        thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_understands_what_the_elevated_process_reports() {
        let results = [Ok(Completion::Done), Ok(Completion::Replug), Err("no\nport".to_owned())];
        let outcomes = [
            Outcome::Ended(Completion::Done),
            Outcome::Ended(Completion::Replug),
            Outcome::Failed("no port".into()),
        ];
        for (result, outcome) in results.iter().zip(outcomes) {
            assert_eq!(parse_report(&result_line(result)), Report::Outcome(outcome));
        }
        assert_eq!(parse_report("message done"), Report::Message("done".into()));
    }

    fn listener() -> TcpListener {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        listener
    }

    /// An elevated process that has connected, says `text`, and ends as `ended` says.
    fn watched(text: &str, ended: ElevatedOutcome) -> (Outcome, Duration) {
        let listener = listener();
        let mut process = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        process.write_all(text.as_bytes()).unwrap();
        // The connection stays open, whatever Windows says of the process.
        let since = Instant::now();
        let outcome = watch(&listener, || {
            thread::sleep(Duration::from_millis(300));
            ended
        });
        drop(process);
        (outcome, since.elapsed())
    }

    #[test]
    fn a_process_that_says_nothing_more_doesnt_hold_the_app_up() {
        let unknown = || ElevatedOutcome::Unknown("the app is closing".into());
        for ended in [unknown(), ElevatedOutcome::Exited(1)] {
            let (outcome, took) = watched("message at work\n", ended);
            assert_eq!(outcome, Outcome::Unknown);
            assert!(took < Duration::from_secs(5), "{took:?}");
        }
        let (outcome, _) = watched("message at work\ndone\n", unknown());
        assert_eq!(outcome, Outcome::Ended(Completion::Done));
        assert_eq!(watch(&listener(), || ElevatedOutcome::Cancelled), Outcome::Declined);
    }

    #[test]
    fn the_digest_is_that_of_one_iphone_and_one_time() {
        let id = r"USB\VID_05AC&PID_12A8\TESTSERIAL0001";
        assert_eq!(digest(id, 1000), digest(&id.to_lowercase(), 1000));
        assert_ne!(digest(id, 1000), digest(id, 1001));
        assert_ne!(digest(id, 1000), digest(r"USB\VID_05AC&PID_12A8\TESTSERIAL0002", 1000));
        assert_eq!(digest(id, 1000).len(), 64);
    }

    /// Read-only: what the setup finds out before it changes anything.
    #[test]
    #[ignore = "needs an iPhone on this PC"]
    fn windows_tells_what_the_setup_needs_to_know_of_a_real_iphone() {
        let iphone = Iphone::all(true).unwrap().into_iter().next().expect("an iPhone");
        let bus_id = iphone.bus_id().unwrap();
        assert!(Iphone::at(&bus_id).unwrap() == Some(iphone.clone()));
        let bench = Administrator { settings: iphone.settings(), iphone };
        let configurations = bench.iphone.configurations().unwrap();
        println!(
            "at {bus_id}, {:?}, {} configurations, {:?} selected, the multiplexor in that at \
             index {:?}, ordinary mode and started: {}",
            bench.settings.state().unwrap(),
            configurations.len(),
            bench.iphone.selected().unwrap().map(|configuration| configuration.value),
            bench.mux_index(),
            bench.is_in_ordinary_mode()
        );
        for interface in [MUX].into_iter().chain(NETWORKS) {
            assert!(bench.iphone.interface_id(interface).is_ok());
            println!("interface {interface} ours: {}", bench.iphone.is_ours(interface).unwrap());
        }
    }

    #[test]
    fn only_the_apps_own_arguments_start_it() {
        let arguments = |text: &str| text.split(' ').map(str::to_owned).collect::<Vec<_>>();
        assert!(main(&[]).is_none());
        assert!(main(&arguments("--data-dir x")).is_none());
        // Without an app to report to, nothing is done.
        assert!(main(&arguments("iphone-carplay-setup 1-1")).is_some());
        assert!(main(&arguments("iphone-carplay-undo 1-1 digest none")).is_some());
    }
}
