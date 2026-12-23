//! The bridge between a simulated iPhone and a simulated head unit.

use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use std::{env, fs, process};

use super::sim::{SimulatedPhone, SimulatedUnit};
use super::*;

/// Longer than any step takes, even on a busy machine: only a failing test waits this long.
const LIMIT: Duration = Duration::from_secs(60);

/// A bridge that runs, and the folder of its pairings.
struct Running {
    stop: Stop,
    bridge: JoinHandle<Result<(), Error>>,
    folder: PathBuf,
}

impl Running {
    fn start(phone: &SimulatedPhone, unit: &SimulatedUnit, name: &str) -> Self {
        let folder = env::temp_dir().join(format!("nac-iphone-{name}-{}", process::id()));
        let route = Route {
            phone: PhoneAddress {
                server: phone.server(),
                bus_id: SimulatedPhone::BUS_ID.to_owned(),
            },
            unit: unit.link(),
            pairings: PairingStore::new(&folder),
        };
        let stop = Stop::new();
        let stopped = stop.clone();
        Self { stop, bridge: thread::spawn(move || run(&route, &stopped)), folder }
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
        self.bridge.join().unwrap()
    }
}

#[test]
fn carries_iap2_and_the_network_between_the_unit_and_the_iphone() {
    let (phone, unit) = (SimulatedPhone::plug_in().unwrap(), SimulatedUnit::start().unwrap());
    let bridge = Running::start(&phone, &unit, "carries");
    // iAP2's first words, and enough to need several packets and transfers each way.
    let mut sent = vec![0xff, 0x55, 0x02, 0x00, 0xee, 0x10];
    unit.send_iap(&sent);
    let bridge = bridge.wait_for("iAP2 answer", || unit.received_iap() == sent);
    assert!(unit.is_configured());
    let long: Vec<_> = (0..200 * 1024u32).map(|at| (at % 251) as u8).collect();
    unit.send_iap(&long);
    sent.extend(long);
    let bridge = bridge.wait_for("whole iAP2 stream", || unit.received_iap().len() == sent.len());
    assert!(unit.received_iap() == sent);
    assert!(phone.received_iap() == sent);

    // Who has 10.10.10.1? Tell 10.10.10.100.
    let mut request = vec![0xff; 6];
    request.extend([0x22, 0x22, 0x22, 0x33, 0xd1, 0x70, 8, 6, 0, 1, 8, 0, 6, 4, 0, 1]);
    request.extend([0x22, 0x22, 0x22, 0x33, 0xd1, 0x70, 10, 10, 10, 100]);
    request.extend([0, 0, 0, 0, 0, 0, 10, 10, 10, 1]);
    unit.send_frame(&request);
    let bridge = bridge.wait_for("ARP answer", || !unit.received_frames().is_empty());
    let answer = &unit.received_frames()[0];
    assert_eq!(answer[..6], request[6..12]);
    assert_eq!(answer[28..32], [10, 10, 10, 1]);

    let folder = bridge.folder.clone();
    bridge.stop.stop();
    assert!(bridge.end().is_ok());
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn ends_with_the_units_device_role_and_knows_the_iphone_again() {
    let phone = SimulatedPhone::plug_in().unwrap();
    let mut folder = PathBuf::new();
    let mut paired = None;
    for _ in 0..2 {
        let unit = SimulatedUnit::start().unwrap();
        let bridge = Running::start(&phone, &unit, "ends");
        unit.send_iap(b"hello");
        let bridge = bridge.wait_for("iAP2 answer", || unit.received_iap() == b"hello");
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
    phone.restart_port_at_import();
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
        unit.send_iap(b"hello");
        let bridge = Running::start(&phone, &unit, "refusals");
        let folder = bridge.folder.clone();
        let deadline = Instant::now() + LIMIT;
        while unit.received_iap() != b"hello" && !bridge.bridge.is_finished() {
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

    let (end, _) = connect(&["InvalidHostID"]);
    assert!(end.is_ok(), "{end:?}");
    assert!(kept_pairing(&folder) != paired);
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
fn an_unplugged_iphone_is_gone_but_one_that_ends_its_service_is_not() {
    let phone = SimulatedPhone::plug_in().unwrap();
    let mut folder = PathBuf::new();
    for unplugs in [false, true] {
        let unit = SimulatedUnit::start().unwrap();
        unit.send_iap(b"hello");
        let bridge = Running::start(&phone, &unit, "leaves");
        folder.clone_from(&bridge.folder);
        if unplugs {
            let bridge = bridge.wait_for("iAP2 answer", || unit.received_iap() == b"hello");
            phone.unplug();
            let end = bridge.end();
            assert!(matches!(end, Err(Error::PhoneGone)), "{end:?}");
        } else {
            phone.end_service(true);
            let end = bridge.end();
            assert!(matches!(end, Err(Error::ServiceEnded)), "{end:?}");
            phone.end_service(false);
        }
    }
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn only_an_iphone_is_asked_to_switch_roles() {
    let request = Setup { request_type: 0x40, request: 0x51, value: 1, index: 0, length: 0 };
    assert!(is_role_switch(0x05ac, &request));
    assert!(!is_role_switch(0x18d1, &request));
    assert!(!is_role_switch(0x05ac, &Setup { request_type: 0xc0, request: 0x53, ..request }));
}

#[test]
fn transfers_to_the_unit_end_with_a_partial_packet() {
    let lengths = |length| ending_transfers(&vec![0; length]).map(<[u8]>::len).collect::<Vec<_>>();
    assert_eq!(lengths(6), [6]);
    assert_eq!(lengths(513), [513]);
    assert_eq!(lengths(1024), [1023, 1]);
    assert!(lengths(0).is_empty());
}
