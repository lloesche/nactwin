//! What goes wrong between attaching an iPhone and CarPlay ends that attempt in time, and the next
//! one works without anybody touching the iPhone.

use std::net::TcpListener;

use nac_iphone::{CAPABILITIES, CARPLAY_MODE};

use super::super::super::bridge::testing::{ask_iphone, read_redir_packet, reset_device};
use super::*;

/// As the iPhone may be when it is attached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Ordinary,
    CarPlay,
    /// It has CarPlay's configurations, but Windows has selected another.
    Half,
}

const MODES: [Mode; 3] = [Mode::Ordinary, Mode::CarPlay, Mode::Half];

/// An iPhone that is set up and paired, and its pairing.
fn iphone(mode: Mode, name: &str) -> (Arc<Pc>, Pairings) {
    let pc = Arc::new(Pc::set_up());
    let pairings = Pairings::with(&pc.phone, name);
    put_into(&pc, mode);
    (pc, pairings)
}

/// Plugs the iPhone in anew and has it be in this mode.
fn put_into(pc: &Pc, mode: Mode) {
    pc.phone.replug();
    // Windows takes it in, with the settings for this mode.
    assert!(pc.device().is_some());
    if mode != Mode::Ordinary {
        let armed = (mode == Mode::CarPlay).then(|| pc.arm().unwrap());
        let functions = pc.open().unwrap();
        functions.control(CARPLAY_MODE, &[], Deadline::after(LIMIT)).unwrap();
        drop(functions);
        let deadline = Instant::now() + LIMIT;
        while pc.device().is_none_or(|device| device.configurations() != 6) {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        drop(armed);
    }
}

/// What the unit does with the iPhone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnitDoes {
    Everything,
    /// It doesn't ask it for CarPlay.
    Nothing,
    /// It asks whether it can do CarPlay, and no more.
    Question,
    /// It resets it again and again.
    Resets,
}

/// An endpoint with CarPlay running, and QEMU's end of it, whose closing would end it.
struct Connected {
    endpoint: IphoneEndpoint,
    _qemu: TcpStream,
}

/// Attaches the iPhone to a unit with a gadget at `gadget`. Returns the endpoint once CarPlay runs,
/// and how it ended if it doesn't get there.
fn attempt(
    pc: &Arc<Pc>,
    gadget: SocketAddr,
    pairings: &Pairings,
    unit: UnitDoes,
    limit: Duration,
) -> Result<Connected, BridgeStatus> {
    let carplay = CarPlay { gadget, pairings: pairings.0.clone() };
    let phone: Arc<dyn Handset> = Arc::clone(pc) as _;
    let endpoint = IphoneEndpoint::start(phone, &carplay, limit, &AtomicBool::new(false))
        .map_err(BridgeStatus::Interrupted)?;
    let mut qemu = connect_qemu(endpoint.listen_addr());
    qemu.set_read_timeout(Some(LIMIT)).unwrap();
    assert_eq!(endpoint.status(), BridgeStatus::Connecting, "CarPlay is still to come");
    if matches!(unit, UnitDoes::Everything | UnitDoes::Question) {
        ask_iphone(&mut qemu, CAPABILITIES);
        // The answer, or that the iPhone is gone.
        if read_redir_packet(&mut qemu, 16).0 == 100 && unit == UnitDoes::Everything {
            switch_roles(&mut qemu);
        }
    }
    let deadline = Instant::now() + LIMIT;
    loop {
        match endpoint.status() {
            BridgeStatus::Attached => return Ok(Connected { endpoint, _qemu: qemu }),
            status if status.has_ended() => return Err(status),
            _ => assert!(Instant::now() < deadline, "neither connected nor ended"),
        }
        if unit == UnitDoes::Resets {
            reset_device(&mut qemu);
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Attaches the iPhone to a unit that does all it should until CarPlay runs: as `nactwin` does it,
/// again if an attempt is interrupted.
fn connect(pc: &Arc<Pc>, pairings: &Pairings, what: &str) {
    let deadline = Instant::now() + LIMIT;
    loop {
        match try_to_connect(pc, pairings) {
            Ok(mut connected) => return connected.endpoint.stop(),
            Err(BridgeStatus::Interrupted(_)) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(200));
            }
            Err(end) => panic!("{what}: {end:?}"),
        }
    }
}

fn try_to_connect(pc: &Arc<Pc>, pairings: &Pairings) -> Result<Connected, BridgeStatus> {
    let unit = SimulatedUnit::start().unwrap();
    unit.identify();
    attempt(pc, unit.link(), pairings, UnitDoes::Everything, ROLE_SWITCH_LIMIT)
}

/// Has an attempt fail for this `reason`. On a busy machine it may be interrupted for another one
/// before, as any may be; then it is made again.
fn interrupt(reason: &str, mut attempt: impl FnMut() -> Result<Connected, BridgeStatus>) {
    let deadline = Instant::now() + LIMIT;
    loop {
        match attempt() {
            Err(BridgeStatus::Interrupted(end)) if end.contains(reason) => return,
            Err(BridgeStatus::Interrupted(_)) if Instant::now() < deadline => {}
            Err(end) => panic!("not {reason:?}: {end:?}"),
            Ok(_) => panic!("not {reason:?}: connected"),
        }
    }
}

#[test]
fn an_iphone_gets_to_carplay_on_every_attach() {
    let (pc, pairings) = iphone(Mode::Ordinary, "every-attach");
    for replugged in [false, true, true, false, true] {
        if replugged {
            pc.phone.replug();
        }
        connect(&pc, &pairings, "attached again");
        assert_eq!(pc.scratch.index(), Some(MUX_INDEX));
    }
}

#[test]
fn an_iphone_that_fails_at_any_step_gets_to_carplay_the_next_time() {
    /// `bRequest` of the question for a network's parameters.
    const NETWORK_PARAMETERS: u8 = 0x80;
    let faults = [
        PhoneFault::Request(CAPABILITIES),
        PhoneFault::Request(CARPLAY_MODE.request),
        PhoneFault::Refusal(CARPLAY_MODE.request),
        PhoneFault::Request(NETWORK_PARAMETERS),
        PhoneFault::Multiplexor,
        PhoneFault::Lockdown,
        PhoneFault::Service,
        PhoneFault::Room,
        PhoneFault::Identification,
    ];
    thread::scope(|scope| {
        for mode in MODES {
            scope.spawn(move || {
                let (pc, pairings) = iphone(mode, &format!("faults-{mode:?}"));
                for fault in faults {
                    let what = format!("{mode:?}, {fault:?}");
                    put_into(&pc, mode);
                    pc.phone.set_fault(Some(fault));
                    if mode == Mode::CarPlay && fault == PhoneFault::Request(CARPLAY_MODE.request) {
                        connect(&pc, &pairings, "in the mode it stays in");
                        pc.phone.set_fault(None);
                        continue;
                    }
                    let reason = match fault {
                        PhoneFault::Request(CAPABILITIES) => "didn't answer the request",
                        PhoneFault::Refusal(_) => "unlock it",
                        PhoneFault::Identification => "didn't accept",
                        _ => "",
                    };
                    interrupt(reason, || try_to_connect(&pc, &pairings));
                    assert_eq!(pc.scratch.index(), Some(MUX_INDEX), "{what}");
                    pc.phone.set_fault(None);
                    connect(&pc, &pairings, &what);
                }
            });
        }
    });
}

/// As a real one does in the first attempt after it was switched into its CarPlay mode.
#[test]
fn an_iphone_that_never_connects_gets_to_carplay_the_next_time() {
    let (pc, pairings) = iphone(Mode::Ordinary, "never-connects");
    pc.phone.set_fault(Some(PhoneFault::Search));
    interrupt("the iPhone doesn't connect", || try_to_connect(&pc, &pairings));
    pc.phone.set_fault(None);
    connect(&pc, &pairings, "the next attempt");
}

#[test]
fn an_iphone_that_would_only_refuse_again_isnt_attached_again() {
    let (pc, pairings) = iphone(Mode::Ordinary, "final");
    pc.phone.set_fault(Some(PhoneFault::Authentication));
    let end = try_to_connect(&pc, &pairings).err();
    let reason = "didn't accept the head unit's authentication";
    assert!(matches!(&end, Some(BridgeStatus::Detached(why)) if why.contains(reason)), "{end:?}");
}

#[test]
fn an_iphone_its_hub_gets_nothing_from_is_not_ready() {
    for mode in MODES {
        let (pc, pairings) = iphone(mode, &format!("hub-{mode:?}"));
        pc.hub_is_silent.store(true, Ordering::SeqCst);
        interrupt("", || try_to_connect(&pc, &pairings));
        pc.hub_is_silent.store(false, Ordering::SeqCst);
        connect(&pc, &pairings, &format!("{mode:?}"));
    }
}

#[test]
fn a_unit_that_doesnt_go_on_gets_the_iphone_anew() {
    let short = Duration::from_secs(2);
    for mode in MODES {
        let (pc, pairings) = iphone(mode, &format!("unit-{mode:?}"));
        let unit = SimulatedUnit::start().unwrap();
        for does in [UnitDoes::Nothing, UnitDoes::Question, UnitDoes::Resets] {
            interrupt("didn't ask the iPhone to switch roles", || {
                attempt(&pc, unit.link(), &pairings, does, short)
            });
        }
        connect(&pc, &pairings, &format!("{mode:?}"));
    }
}

#[test]
fn a_unit_without_a_gadget_or_without_iap2_ends_the_attempt() {
    let (pc, pairings) = iphone(Mode::Ordinary, "no-gadget");
    // Its link takes the connection and says nothing.
    let link = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let silent = link.local_addr().unwrap();
    let unit = SimulatedUnit::start().unwrap();
    for (gadget, expected) in [(silent, "didn't become a USB device"), (unit.link(), "iAP2 link")] {
        interrupt(expected, || {
            attempt(&pc, gadget, &pairings, UnitDoes::Everything, ROLE_SWITCH_LIMIT)
        });
    }
    connect(&pc, &pairings, "with a gadget and iAP2");
}

#[test]
fn a_unit_that_leaves_carplay_gets_the_iphone_anew() {
    let (pc, pairings) = iphone(Mode::Ordinary, "unit-leaves");
    let unit = SimulatedUnit::start().unwrap();
    unit.identify();
    let connected = attempt(&pc, unit.link(), &pairings, UnitDoes::Everything, ROLE_SWITCH_LIMIT);
    let connected = connected.unwrap_or_else(|end| panic!("{end:?}"));
    unit.become_host();
    let end = end_of(&connected.endpoint);
    assert!(matches!(end, BridgeStatus::Interrupted(_)), "{end:?}");
    drop(connected);
    connect(&pc, &pairings, "with the unit back");
}

#[test]
fn a_session_that_ends_leads_to_a_new_one() {
    let (pc, pairings) = iphone(Mode::Ordinary, "session-ends");
    let unit = SimulatedUnit::start().unwrap();
    unit.identify();
    let connected = attempt(&pc, unit.link(), &pairings, UnitDoes::Everything, ROLE_SWITCH_LIMIT);
    let connected = connected.unwrap_or_else(|end| panic!("{end:?}"));
    unit.end_carplay();
    let end = end_of(&connected.endpoint);
    assert!(
        matches!(&end, BridgeStatus::Interrupted(why) if why.contains("ended CarPlay")),
        "{end:?}"
    );
    drop(connected);
    connect(&pc, &pairings, "after the session");
}

#[test]
fn an_iphone_waits_for_its_user_and_says_so() {
    let (pc, pairings) = (Arc::new(Pc::set_up()), Pairings::new("user"));
    pc.phone.ignore_trust();
    let unit = SimulatedUnit::start().unwrap();
    let endpoint = start(&pc, unit.link(), &pairings);
    let mut qemu = connect_qemu(endpoint.listen_addr());
    switch_roles(&mut qemu);
    wait_for(
        &endpoint,
        "question for the user",
        || matches!(endpoint.status(), BridgeStatus::WaitingForUser(what) if what.contains("Trust")),
    );
    pc.phone.unplug();
    let end = end_of(&endpoint);
    assert!(matches!(end, BridgeStatus::Unplugged(_)), "{end:?}");
}

#[test]
fn a_question_without_an_answer_holds_up_nothing_else() {
    let pc = Arc::new(Pc::set_up());
    pc.phone.set_fault(Some(PhoneFault::Request(CAPABILITIES)));
    let server = PhoneServer::start(pc).unwrap();
    let client = import(&server, server.token()).unwrap();
    let device = UsbDevice::new(client.try_clone().unwrap(), client, 0).unwrap();
    let asked = Instant::now();
    let question =
        Setup { request_type: 0xc0, request: CAPABILITIES, value: 0, index: 0, length: 4 };
    let answer = device.start_control(question, Vec::new());
    let status = Setup { request_type: 0x80, request: 0, value: 0, index: 0, length: 2 };
    assert_eq!(device.control_in(status).unwrap(), [0, 0]);
    assert_eq!(answer.wait(Duration::ZERO), Ok(None));
    assert!(answer.wait(LIMIT).is_err());
    assert!(asked.elapsed() < Duration::from_secs(5), "less than its clients wait");
    assert!(server.failure().is_some_and(|reason| reason.contains("didn't answer")));
}

/// Windows has no limit for the request that starts a network.
#[test]
fn an_iphone_that_keeps_windows_waiting_doesnt_keep_the_app_from_stopping() {
    const SET_INTERFACE: u8 = 0x0b;
    let (pc, pairings) = iphone(Mode::CarPlay, "stuck");
    pc.phone.set_fault(Some(PhoneFault::Request(SET_INTERFACE)));
    let unit = SimulatedUnit::start().unwrap();
    let mut endpoint = start(&pc, unit.link(), &pairings);
    let mut qemu = connect_qemu(endpoint.listen_addr());
    switch_roles(&mut qemu);
    wait_for(&endpoint, "request to start a network", || pc.phone.has_ignored_a_request());
    let stopping = Instant::now();
    endpoint.stop();
    assert!(stopping.elapsed() < LIMIT / 4);
    interrupt("unplug it", || try_to_connect(&pc, &pairings));

    pc.phone.set_fault(None);
    pc.phone.unplug();
    pc.phone.replug();
    connect(&pc, &pairings, "plugged in again");
}

#[test]
fn a_detach_while_the_iphone_ignores_the_switch_puts_windows_choice_back() {
    let (pc, pairings) = iphone(Mode::Ordinary, "ignored");
    pc.phone.set_fault(Some(PhoneFault::Request(CARPLAY_MODE.request)));
    let unit = SimulatedUnit::start().unwrap();
    let mut endpoint = start(&pc, unit.link(), &pairings);
    let mut qemu = connect_qemu(endpoint.listen_addr());
    switch_roles(&mut qemu);
    wait_for(&endpoint, "request for CarPlay mode", || pc.phone.has_ignored_a_request());
    endpoint.stop();
    assert_eq!(pc.scratch.index(), Some(MUX_INDEX));
}
