//! The bridge between a simulated iPhone and a simulated head unit.

use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Instant;
use std::{env, fs, process};

use super::carplay::wire::{ACK, GREETING};
use super::sim::iap2::packet;
use super::sim::{Fault, SimulatedPhone, SimulatedUnit, UnitFault};
use super::*;

/// Longer than any step takes, even on a busy machine: only a failing test waits this long.
const LIMIT: Duration = Duration::from_secs(60);

/// A bridge that runs, and the folder of its pairings.
struct Running {
    stop: Stop,
    bridge: JoinHandle<Result<(), Error>>,
    progress: Arc<Mutex<Progress>>,
    folder: PathBuf,
}

fn pairings(name: &str) -> PathBuf {
    env::temp_dir().join(format!("nac-iphone-{name}-{}", process::id()))
}

impl Running {
    fn start(phone: &SimulatedPhone, unit: &SimulatedUnit, name: &str) -> Self {
        Self::start_at(phone, unit.link(), name)
    }

    fn start_at(phone: &SimulatedPhone, unit: SocketAddr, name: &str) -> Self {
        let folder = pairings(name);
        let route = Route {
            phone: PhoneAddress {
                server: phone.server(),
                bus_id: SimulatedPhone::BUS_ID.to_owned(),
            },
            unit,
            pairings: PairingStore::new(&folder),
        };
        let stop = Stop::new();
        let stopped = stop.clone();
        let progress = Arc::new(Mutex::new(Progress::Connecting));
        let told = Arc::clone(&progress);
        let tell = move |progress| *lock(&told) = progress;
        let bridge = thread::spawn(move || run(&route, &stopped, &tell));
        Self { stop, bridge, progress, folder }
    }

    /// Waits until CarPlay runs.
    fn connected(self) -> Self {
        let progress = Arc::clone(&self.progress);
        self.wait_for("connection", || *lock(&progress) == Progress::Connected)
    }

    /// Stops it, which is no error, and deletes its pairings.
    fn finish(self) {
        let folder = self.folder.clone();
        self.stop.stop();
        let end = self.end();
        assert!(end.is_ok(), "{end:?}");
        fs::remove_dir_all(folder).unwrap();
    }

    fn wait_for(self, what: &str, mut done: impl FnMut() -> bool) -> Self {
        let deadline = Instant::now() + LIMIT;
        while !done() {
            if self.bridge.is_finished() {
                panic!("the bridge ended before the {what}: {:?}", self.bridge.join());
            }
            assert!(Instant::now() < deadline, "no {what}");
            thread::sleep(Duration::from_millis(10));
        }
        self
    }

    fn end(self) -> Result<(), Error> {
        self.end_within(LIMIT)
    }

    fn end_within(self, limit: Duration) -> Result<(), Error> {
        let deadline = Instant::now() + limit;
        while !self.bridge.is_finished() {
            assert!(Instant::now() < deadline, "the bridge goes on");
            thread::sleep(Duration::from_millis(10));
        }
        self.bridge.join().unwrap()
    }
}

#[test]
fn carries_iap2_and_the_network_between_the_unit_and_the_iphone() {
    let (phone, unit) = (SimulatedPhone::plug_in().unwrap(), SimulatedUnit::start().unwrap());
    let bridge = Running::start(&phone, &unit, "carries");
    // iAP2's first words, and enough to need several packets and transfers each way.
    let mut sent = GREETING.to_vec();
    unit.send_iap(&sent);
    let bridge = bridge.wait_for("iAP2 answer", || unit.received_iap() == sent);
    assert!(unit.is_configured());
    let long: Vec<_> = (0..200u8).flat_map(|it| packet(ACK, it, 0, 10, &[it; 1024])).collect();
    unit.send_iap(&long);
    sent.extend(long);
    let bridge = bridge.wait_for("whole iAP2 stream", || unit.received_iap().len() == sent.len());
    assert!(unit.received_iap() == sent);
    assert!(phone.received_iap() == sent);
    bridge.finish();
}

#[test]
fn frames_pass_between_the_unit_and_the_iphones_first_network() {
    const UNIT: [u8; 6] = [2, 0, 0, 0, 0, 0x10];
    let (phone, unit) = (SimulatedPhone::plug_in().unwrap(), SimulatedUnit::start().unwrap());
    unit.identify();
    // Who has 10.10.10.1? Tell 10.10.10.100.
    let mut request = [[0xff; 6], UNIT].concat();
    request.extend([8, 6, 0, 1, 8, 0, 6, 4, 0, 1]);
    request.extend(UNIT);
    request.extend([10, 10, 10, 100, 0, 0, 0, 0, 0, 0, 10, 10, 10, 1]);
    unit.send_frame(&request);
    // Besides the iPhone's questions for the CarPlay service.
    let answer = || unit.received_frames().into_iter().find(|frame| frame.starts_with(&UNIT));
    // It takes frames only because the bridge reads its notifications.
    let bridge =
        Running::start(&phone, &unit, "network").wait_for("ARP answer", || answer().is_some());
    let answer = answer().unwrap();
    assert_eq!(answer[6..12], SimulatedPhone::NEIGHBOUR);
    assert_eq!(answer[28..32], [10, 10, 10, 1]);
    assert_eq!(phone.received_frames()[0], request);
    assert!(!phone.shares_network());
    bridge.finish();
}

#[test]
fn a_network_that_opens_late_gets_the_newest_frames() {
    let (phone, unit) = (SimulatedPhone::plug_in().unwrap(), SimulatedUnit::start().unwrap());
    phone.set_fault(Some(Fault::Network));
    unit.identify();
    let bridge =
        Running::start(&phone, &unit, "late").wait_for("announcement", || unit.has_announced());
    // No answers to the iPhone's questions between these, which are of a kind nobody answers.
    unit.set_fault(Some(UnitFault::Announcement));
    let frame = |number: u8| [&[2; 12][..], &[0x88, 0xb5, number]].concat();
    (0..100).for_each(|number| unit.send_frame(&frame(number)));
    let bridge = bridge.wait_for("frames to be sent", || unit.has_sent_frames());
    // Longer than the bridge needs for the last of them.
    thread::sleep(Duration::from_secs(1));
    phone.set_fault(None);
    let bridge = bridge.wait_for("last frame", || phone.received_frames().contains(&frame(99)));
    // The announcement was under way.
    let expected: Vec<_> = (84..100).map(frame).collect();
    assert_eq!(phone.received_frames()[1..17], expected);
    bridge.finish();
}

#[test]
fn carplay_starts_once_the_unit_has_logged_on() {
    let (phone, unit) = (SimulatedPhone::plug_in().unwrap(), SimulatedUnit::start().unwrap());
    let bridge = Running::start(&phone, &unit, "carplay")
        .wait_for("gadget to be configured", || unit.is_configured());
    // Longer than the bridge would take to start its network, were it not for the login.
    thread::sleep(Duration::from_secs(2));
    assert!(!unit.network_is_up());
    unit.identify();
    let bridge = bridge.connected();
    assert!(unit.network_is_up() && phone.is_connected());
    assert_eq!(phone.identified_interface(), Some(3));
    assert_eq!(unit.received_messages(), [0x1d02, 0xaa00, 0xaa02, 0xaa05]);
    assert!(!phone.shares_network());
    bridge.finish();
}

/// Runs a bridge that fails, with a paired iPhone.
fn failure(phone: &SimulatedPhone, unit: &SimulatedUnit, name: &str) -> Error {
    phone.pair(&PairingStore::new(pairings(name))).unwrap();
    let end = Running::start(phone, unit, name).end();
    fs::remove_dir_all(pairings(name)).unwrap();
    end.expect_err(name)
}

#[test]
fn whoever_doesnt_go_on_ends_the_attempt_with_a_reason() {
    let phones = [
        (Fault::Service, "iAP2 link"),
        (Fault::Identification, "didn't accept what the head unit says"),
        (Fault::Authentication, "didn't accept the head unit's authentication"),
        (Fault::Notifications, "refused"),
    ];
    let units = [
        (UnitFault::Announcement, "hasn't announced"),
        (UnitFault::Connection, "no connection stands"),
    ];
    let check = |phone_fault: Option<Fault>, unit_fault: Option<UnitFault>, reason: &str| {
        let (phone, unit) = (SimulatedPhone::plug_in().unwrap(), SimulatedUnit::start().unwrap());
        phone.set_fault(phone_fault);
        unit.set_fault(unit_fault);
        unit.identify();
        let err = failure(&phone, &unit, &format!("{phone_fault:?}-{unit_fault:?}"));
        assert!(err.to_string().contains(reason), "{phone_fault:?}, {unit_fault:?}: {err}");
        let is_final = phone_fault == Some(Fault::Authentication);
        assert_eq!(err.is_final(), is_final, "{err}");
    };
    thread::scope(|scope| {
        for (fault, reason) in phones {
            scope.spawn(move || check(Some(fault), None, reason));
        }
        for (fault, reason) in units {
            scope.spawn(move || check(None, Some(fault), reason));
        }
    });
}

#[test]
fn an_endpoint_that_fails_while_carplay_runs_ends_it() {
    let faults = [
        (None, Some(UnitFault::Network)),
        (Some(Fault::Frames), None),
        (Some(Fault::Notifications), None),
    ];
    for (phone_fault, unit_fault) in faults {
        let (phone, unit) = (SimulatedPhone::plug_in().unwrap(), SimulatedUnit::start().unwrap());
        unit.identify();
        let bridge = Running::start(&phone, &unit, "stalls").connected();
        phone.set_fault(phone_fault);
        unit.set_fault(unit_fault);
        let folder = bridge.folder.clone();
        // For the iPhone to refuse.
        unit.send_frame(&[2; 60]);
        let end = bridge.end_within(LIMIT / 4);
        assert!(matches!(end, Err(Error::Usb(UsbError::Stalled))), "{phone_fault:?}: {end:?}");
        fs::remove_dir_all(folder).unwrap();
    }
}

#[test]
fn an_iphone_that_says_nothing_may_be_asking_its_user() {
    let (phone, unit) = (SimulatedPhone::plug_in().unwrap(), SimulatedUnit::start().unwrap());
    phone.set_fault(Some(Fault::Search));
    unit.identify();
    let bridge = Running::start(&phone, &unit, "asks")
        .wait_for("login", || unit.received_messages().contains(&0xaa05));
    let progress = Arc::clone(&bridge.progress);
    let looks =
        |progress| matches!(progress, Progress::WaitsForUser(what) if what.contains("Look"));
    bridge.wait_for("word to its user", || looks(*lock(&progress))).finish();
}

#[test]
fn carplay_that_ends_ends_the_bridge_and_another_one_gets_there_again() {
    let (phone, unit) = (SimulatedPhone::plug_in().unwrap(), SimulatedUnit::start().unwrap());
    unit.identify();
    let bridge = Running::start(&phone, &unit, "session").connected();
    unit.end_carplay();
    let end = bridge.end();
    assert!(matches!(end, Err(Error::CarPlayEnded(Side::Unit))), "{end:?}");
    Running::start(&phone, &unit, "session").connected().finish();
}

#[test]
fn an_iphone_stuck_in_its_last_session_connects_after_another_request_for_its_mode() {
    let (phone, unit) = (SimulatedPhone::plug_in().unwrap(), SimulatedUnit::start().unwrap());
    unit.identify();
    Running::start(&phone, &unit, "stuck").connected().finish();
    phone.set_fault(Some(Fault::Request(CARPLAY_MODE.request)));
    let bridge = Running::start(&phone, &unit, "stuck")
        .wait_for("request for its mode", || phone.has_ignored_a_request())
        .wait_for("login", || unit.received_messages().contains(&0xaa05))
        .wait_for("announcement", || unit.has_announced());
    // An iPhone that isn't stuck connects sooner.
    thread::sleep(Duration::from_secs(3));
    assert!(!phone.is_connected());
    bridge.finish();
    phone.set_fault(None);
    Running::start(&phone, &unit, "stuck").connected().finish();
}

#[test]
fn what_the_iphone_says_outweighs_a_unit_without_a_gadget() {
    // Its link takes the connection and says nothing.
    let link = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let start = |phone: &SimulatedPhone, name: &str| {
        Running::start_at(phone, link.local_addr().unwrap(), name)
    };
    thread::scope(|scope| {
        scope.spawn(|| {
            // Its user takes longer than the unit has.
            let phone = SimulatedPhone::plug_in().unwrap();
            phone.ignore_trust();
            let bridge = start(&phone, "denied")
                .wait_for("question for trust", || phone.has_asked_for_trust());
            thread::sleep(Duration::from_secs(17));
            phone.deny_trust();
            let end = bridge.end();
            assert!(matches!(end, Err(Error::Lockdown(LockdownError::Denied))), "{end:?}");
        });
        scope.spawn(|| {
            // One that fails at once doesn't wait for the unit.
            let phone = SimulatedPhone::plug_in().unwrap();
            phone.set_fault(Some(Fault::Refusal(CARPLAY_MODE.request)));
            let started = Instant::now();
            let end = start(&phone, "refuses").end();
            assert!(matches!(end, Err(Error::ModeRefused)), "{end:?}");
            assert!(started.elapsed() < Duration::from_secs(10));
        });
    });
}

#[test]
fn a_locked_iphone_that_keeps_its_key_is_waited_for() {
    let (phone, unit) = (SimulatedPhone::plug_in().unwrap(), SimulatedUnit::start().unwrap());
    phone.refuse_sessions(&["PasswordProtected"]);
    unit.identify();
    Running::start(&phone, &unit, "locked").connected().finish();
}

#[test]
fn a_stop_ends_every_wait_at_once() {
    let faults = [Fault::Multiplexor, Fault::Service, Fault::Search];
    thread::scope(|scope| {
        for fault in faults {
            scope.spawn(move || {
                let phone = SimulatedPhone::plug_in().unwrap();
                let unit = SimulatedUnit::start().unwrap();
                let name = format!("stop-{fault:?}");
                phone.pair(&PairingStore::new(pairings(&name))).unwrap();
                phone.set_fault(Some(fault));
                unit.identify();
                let bridge = Running::start(&phone, &unit, &name);
                // By then it waits.
                thread::sleep(Duration::from_secs(4));
                let stopping = Instant::now();
                bridge.finish();
                assert!(stopping.elapsed() < Duration::from_secs(3), "{fault:?}");
            });
        }
    });
}

#[test]
fn an_iphone_unplugged_at_any_time_is_gone() {
    type HasCome = fn(&SimulatedPhone) -> bool;
    let phone = SimulatedPhone::plug_in().unwrap();
    let times: [(&str, HasCome); 3] = [
        ("first iAP2 bytes", |phone| !phone.received_iap().is_empty()),
        ("identification", |phone| phone.identified_interface().is_some()),
        ("connection", SimulatedPhone::is_connected),
    ];
    for (what, has_come) in times {
        let unit = SimulatedUnit::start().unwrap();
        unit.identify();
        let bridge = Running::start(&phone, &unit, "gone").wait_for(what, || has_come(&phone));
        phone.unplug();
        let end = bridge.end();
        assert!(matches!(end, Err(Error::PhoneGone)), "{what}: {end:?}");
        phone.replug();
    }
    fs::remove_dir_all(pairings("gone")).unwrap();
}

#[test]
fn ends_with_the_units_device_role_and_knows_the_iphone_again() {
    let phone = SimulatedPhone::plug_in().unwrap();
    let mut folder = PathBuf::new();
    let mut paired = None;
    for _ in 0..2 {
        let unit = SimulatedUnit::start().unwrap();
        let bridge = Running::start(&phone, &unit, "ends");
        unit.send_iap(&GREETING);
        let bridge = bridge.wait_for("iAP2 answer", || unit.received_iap() == GREETING);
        folder.clone_from(&bridge.folder);
        unit.become_host();
        let end = bridge.end();
        assert!(matches!(end, Err(Error::UnitGone)), "{end:?}");
        // The second time, the iPhone's user isn't asked again.
        let kept = kept_pairing(&folder);
        assert!(paired.is_none_or(|paired| paired == kept));
        paired = Some(kept);
    }
    assert_eq!(phone.role_switches(), 0);
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn says_that_a_restarted_port_cost_the_iphone_its_carplay_mode() {
    let (phone, unit) = (SimulatedPhone::plug_in().unwrap(), SimulatedUnit::start().unwrap());
    phone.set_fault(Some(Fault::Port));
    let end = Running::start(&phone, &unit, "restarted").end();
    assert!(matches!(end, Err(Error::ModeLost)), "{end:?}");
}

/// The file of the only pairing in `folder`.
fn kept_pairing(folder: &Path) -> Vec<u8> {
    let kept = fs::read_dir(folder).unwrap().next().unwrap().unwrap().path();
    fs::read(kept).unwrap()
}

#[test]
fn only_a_forgotten_pairing_is_made_again() {
    let phone = SimulatedPhone::plug_in().unwrap();
    let connect = |refusals: &[&'static str]| {
        phone.refuse_sessions(refusals);
        let unit = SimulatedUnit::start().unwrap();
        unit.send_iap(&GREETING);
        let bridge = Running::start(&phone, &unit, "refusals");
        let folder = bridge.folder.clone();
        let deadline = Instant::now() + LIMIT;
        while unit.received_iap() != GREETING && !bridge.bridge.is_finished() {
            assert!(Instant::now() < deadline, "neither connected nor refused");
            thread::sleep(Duration::from_millis(10));
        }
        bridge.stop.stop();
        (bridge.end(), folder)
    };
    let (end, folder) = connect(&[]);
    assert!(end.is_ok(), "{end:?}");
    let paired = kept_pairing(&folder);

    // A locked iPhone is waited for.
    let (end, _) = connect(&["PasswordProtected", "PasswordProtected"]);
    assert!(end.is_ok(), "{end:?}");
    assert!(kept_pairing(&folder) == paired);

    let (end, _) = connect(&["SessionInactive"]);
    let refused = matches!(
        &end,
        Err(Error::Lockdown(LockdownError::Refused { error, .. })) if error == "SessionInactive"
    );
    assert!(refused, "{end:?}");
    assert!(kept_pairing(&folder) == paired);

    for forgotten in ["InvalidHostID", "InvalidPairRecord"] {
        let paired = kept_pairing(&folder);
        let (end, _) = connect(&[forgotten]);
        assert!(end.is_ok(), "{end:?}");
        assert!(kept_pairing(&folder) != paired, "{forgotten}");
    }
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn an_iphone_unplugged_while_it_asks_for_trust_is_gone() {
    let (phone, unit) = (SimulatedPhone::plug_in().unwrap(), SimulatedUnit::start().unwrap());
    phone.ignore_trust();
    let bridge = Running::start(&phone, &unit, "untrusted")
        .wait_for("question for trust", || phone.has_asked_for_trust());
    phone.unplug();
    let end = bridge.end();
    assert!(matches!(end, Err(Error::PhoneGone)), "{end:?}");
}

#[test]
fn only_an_iphone_the_server_doesnt_have_is_gone() {
    for (fails, unplugged) in [(true, false), (false, true)] {
        let (phone, unit) = (SimulatedPhone::plug_in().unwrap(), SimulatedUnit::start().unwrap());
        if fails {
            phone.set_fault(Some(Fault::Import));
        }
        if unplugged {
            phone.unplug();
        }
        let end = Running::start(&phone, &unit, "refused").end();
        let is_gone = matches!(end, Err(Error::PhoneGone));
        assert!(
            is_gone == unplugged && (is_gone || matches!(end, Err(Error::Import(_)))),
            "{end:?}"
        );
    }
}

#[test]
fn an_unplugged_iphone_is_gone_but_one_that_ends_its_service_is_not() {
    let phone = SimulatedPhone::plug_in().unwrap();
    let mut folder = PathBuf::new();
    for unplugs in [false, true] {
        let unit = SimulatedUnit::start().unwrap();
        unit.send_iap(&GREETING);
        let bridge = Running::start(&phone, &unit, "leaves");
        folder.clone_from(&bridge.folder);
        if unplugs {
            let bridge = bridge.wait_for("iAP2 answer", || unit.received_iap() == GREETING);
            phone.unplug();
            let end = bridge.end();
            assert!(matches!(end, Err(Error::PhoneGone)), "{end:?}");
        } else {
            phone.set_fault(Some(Fault::OpenService));
            let end = bridge.end();
            assert!(matches!(end, Err(Error::ServiceEnded)), "{end:?}");
            phone.set_fault(None);
        }
    }
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn transfers_to_the_unit_end_with_a_partial_packet() {
    let lengths = |length| ending_transfers(&vec![0; length]).map(<[u8]>::len).collect::<Vec<_>>();
    assert_eq!(lengths(6), [6]);
    assert_eq!(lengths(513), [513]);
    assert_eq!(lengths(1024), [1023, 1]);
    assert!(lengths(0).is_empty());
}
