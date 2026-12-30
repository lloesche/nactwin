//! The car's coding, read and changed through the unit's own services.

use std::fmt;
use std::io::{Read, Write};

use nac_coding_link::zones::{self, Zone};
use nac_coding_link::{ZoneChange, hex};

use crate::dbus::{self, Arguments, Bus, Method};

#[derive(Debug)]
pub enum Error {
    Bus(dbus::Error),
    /// The coding service refused to read or write, with its reason's number, or answered with
    /// something else.
    Refused(Vec<u8>),
    /// The unit's node state manager refused something about the diagnosis mode, with the reason's
    /// number.
    Session(i32),
    /// The unit was in its diagnosis mode before the change.
    SessionActive,
    /// The diagnosis mode may still be on, as switching it off didn't work.
    SessionLeftOpen(Box<Error>),
    /// The coding service has no such zone, or one of another length.
    NoSuchZone(u16),
    /// A zone's content before the change isn't the expected one.
    Unexpected {
        zone: u16,
        found: Vec<u8>,
    },
    /// A change failed before the writing began.
    NothingWritten(Box<Error>),
    /// Something went wrong after the writing began.
    Incomplete {
        /// What did; nothing if the unit took everything but reports other contents.
        problems: Vec<Error>,
        zones: Vec<Outcome>,
    },
}

/// What a zone has after a change that was begun.
#[derive(Debug)]
pub struct Outcome {
    pub change: ZoneChange,
    /// Its content, if it could be read.
    pub found: Option<Vec<u8>>,
}

impl Outcome {
    fn is_as_wanted(&self) -> bool {
        self.found.as_ref() == Some(&self.change.new)
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { change: ZoneChange { zone, old, new }, found } = self;
        let Some(found) = found else {
            return write!(f, "zone {zone:04X} can't be read");
        };
        write!(f, "zone {zone:04X} has ")?;
        match found {
            found if found == new => write!(f, "the new value {}", hex(new)),
            found if found == old => write!(f, "the old value {}", hex(old)),
            found => write!(f, "{}, neither the old nor the new value", hex(found)),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bus(err) => write!(f, "{err}"),
            Self::Refused(answer) => write!(f, "the coding service refused ({})", hex(answer)),
            Self::Session(code) => write!(
                f,
                "the unit didn't switch its diagnosis mode (code {code}); is a diagnostic tool \
                 connected to the car?"
            ),
            Self::SessionActive => f.write_str(
                "the unit is in diagnosis mode already: a diagnostic tool is connected, or an \
                 earlier change left the mode on. Disconnect the tool. If there is none, switch \
                 the ignition off and lock the car until the screen has been dark for five \
                 minutes. Then try again",
            ),
            Self::SessionLeftOpen(err) => write!(
                f,
                "the unit may still be in diagnosis mode ({err}); switch the ignition off and lock \
                 the car until the screen has been dark for five minutes"
            ),
            Self::NoSuchZone(zone) => write!(f, "the unit has no such coding zone ({zone:04X})"),
            Self::Unexpected { zone, found } => write!(
                f,
                "the coding was changed by something else meanwhile (zone {zone:04X} has {} now)",
                hex(found)
            ),
            Self::NothingWritten(err) => write!(f, "nothing was written: {err}"),
            Self::Incomplete { problems, zones } => {
                if problems.is_empty() {
                    f.write_str("the unit doesn't report the new values")?;
                }
                write_list(f, problems)?;
                f.write_str(". Now ")?;
                write_list(f, zones)
            }
        }
    }
}

fn write_list(f: &mut fmt::Formatter<'_>, items: &[impl fmt::Display]) -> fmt::Result {
    for (index, item) in items.iter().enumerate() {
        write!(f, "{}{item}", if index == 0 { "" } else { "; " })?;
    }
    Ok(())
}

impl std::error::Error for Error {}

impl From<dbus::Error> for Error {
    fn from(err: dbus::Error) -> Self {
        Self::Bus(err)
    }
}

const CODING_SERVICE: Method = Method {
    destination: "org.ovip.diag.service.telecoding",
    path: "/com/contiautomotive/DiagService",
    interface: "com.contiautomotive.diagnostic.service",
    member: "DiagsvcFunction",
};

const SET_SESSION_STATE: Method = Method {
    destination: "org.genivi.NodeStateManager",
    path: "/org/genivi/NodeStateManager/Consumer",
    interface: "org.genivi.NodeStateManager.Consumer",
    member: "SetSessionState",
};

const GET_SESSION_STATE: Method = Method { member: "GetSessionState", ..SET_SESSION_STATE };

/// The session that is the unit's diagnosis mode.
const DIAGNOSIS: &str = "DiagnosisSession";

/// The states of a session, and the driver's seat, which a session belongs to, and the code for
/// success, all as the unit's node state manager numbers them.
const INACTIVE: i32 = 1;
const ACTIVE: i32 = 2;
const DRIVER: i32 = 1;
const OK: i32 = 1;

/// The car's coding, through the unit's own services on its system bus.
#[derive(Debug)]
pub struct Coding<S, C> {
    bus: Bus<S>,
    connect: C,
}

impl<S: Read + Write, C: FnMut() -> Result<Bus<S>, dbus::Error>> Coding<S, C> {
    /// `connect` connects to the system bus, now and if the connection has to be replaced.
    pub fn connect(mut connect: C) -> Result<Self, Error> {
        Ok(Self { bus: connect()?, connect })
    }

    /// Reads a zone.
    pub fn read(&mut self, zone: Zone) -> Result<Vec<u8>, Error> {
        let answer = self.function(u32::from(zone.function) << 16, &[])?;
        if answer.len() == zone.len { Ok(answer) } else { Err(Error::Refused(answer)) }
    }

    /// Makes all changes if every zone still has its old content, else none, and reads the zones
    /// back.
    ///
    /// The unit takes changes only in its diagnosis mode, and stores them in its flash when that
    /// ends. There is no output in here, which could fail when the connection to the user breaks;
    /// the caller holds back signals. So nothing leaves the unit in its diagnosis mode.
    pub fn change(&mut self, changes: &[ZoneChange]) -> Result<(), Error> {
        let zones = self.begin(changes).map_err(|err| Error::NothingWritten(Box::new(err)))?;
        let mut targets = zones.iter().zip(changes);
        let written = targets.try_for_each(|(zone, change)| self.write(*zone, &change.new));
        let left = self.leave_diagnosis_mode();

        let mut outcome = |(zone, change): (&Zone, &ZoneChange)| Outcome {
            change: change.clone(),
            found: self.read(*zone).ok(),
        };
        let zones: Vec<_> = zones.iter().zip(changes).map(&mut outcome).collect();
        let problems: Vec<_> = [written, left].into_iter().filter_map(Result::err).collect();
        if problems.is_empty() && zones.iter().all(Outcome::is_as_wanted) {
            Ok(())
        } else {
            Err(Error::Incomplete { problems, zones })
        }
    }

    /// Checks that all changes can be made, enters the diagnosis mode, and returns the zones.
    fn begin(&mut self, changes: &[ZoneChange]) -> Result<Vec<Zone>, Error> {
        let zones = changes.iter().map(zone_of).collect::<Result<Vec<_>, _>>()?;
        for (zone, change) in zones.iter().zip(changes) {
            let found = self.read(*zone)?;
            if found != change.old {
                return Err(Error::Unexpected { zone: zone.id, found });
            }
        }
        if self.is_in_diagnosis_mode()? {
            return Err(Error::SessionActive);
        }

        self.enter_diagnosis_mode()?;
        Ok(zones)
    }

    /// Writes a zone, for which the unit must be in its diagnosis mode.
    fn write(&mut self, zone: Zone, content: &[u8]) -> Result<(), Error> {
        let answer = self.function(zone.function.into(), content)?;
        if answer.is_empty() { Ok(()) } else { Err(Error::Refused(answer)) }
    }

    fn is_in_diagnosis_mode(&mut self) -> Result<bool, Error> {
        let arguments = Arguments::default().string(DIAGNOSIS).int32(DRIVER);
        match self.bus.call(GET_SESSION_STATE, arguments)?.int32s()? {
            [state, OK] => Ok(state != INACTIVE),
            [_, code] => Err(Error::Session(code)),
        }
    }

    /// Enters the diagnosis mode. After an error it isn't on, unless that is
    /// [`Error::SessionLeftOpen`].
    fn enter_diagnosis_mode(&mut self) -> Result<(), Error> {
        let entered = self.set_diagnosis_mode(ACTIVE);
        if !matches!(entered, Ok(()) | Err(Error::Session(_))) {
            // It may be on, though its answer is missing.
            self.leave_diagnosis_mode()?;
        }
        entered
    }

    /// Leaves the diagnosis mode, if necessary with a new connection to the bus, which then
    /// replaces the old one.
    fn leave_diagnosis_mode(&mut self) -> Result<(), Error> {
        self.set_diagnosis_mode(INACTIVE)
            .or_else(|_| {
                self.bus = (self.connect)()?;
                self.set_diagnosis_mode(INACTIVE)
            })
            .map_err(|err| Error::SessionLeftOpen(Box::new(err)))
    }

    fn set_diagnosis_mode(&mut self, state: i32) -> Result<(), Error> {
        let arguments = Arguments::default()
            .string(DIAGNOSIS)
            .string(env!("CARGO_PKG_NAME"))
            .int32(DRIVER)
            .int32(state);
        match self.bus.call(SET_SESSION_STATE, arguments)?.int32s()? {
            [OK] => Ok(()),
            [code] => Err(Error::Session(code)),
        }
    }

    /// Calls a function of the coding service, whose answer ends with a big-endian result:
    /// positive if it succeeded.
    fn function(&mut self, function: u32, data: &[u8]) -> Result<Vec<u8>, Error> {
        let request = [&function.to_be_bytes(), data].concat();
        let reply = self.bus.call(CODING_SERVICE, Arguments::default().bytes(&request))?;
        let answer = reply.bytes()?;
        match answer.split_last_chunk() {
            Some((data, result)) if i32::from_be_bytes(*result) > 0 => Ok(data.to_vec()),
            _ => Err(Error::Refused(answer.to_vec())),
        }
    }
}

/// The zone that `change` is about, if both contents have its length.
fn zone_of(change: &ZoneChange) -> Result<Zone, Error> {
    zones::find(change.zone)
        .filter(|zone| change.old.len() == zone.len && change.new.len() == zone.len)
        .ok_or(Error::NoSuchZone(change.zone))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use super::*;
    use crate::dbus::testing::{Answer, FakeBus};

    const INTERNET: Zone = Zone { id: 0x2114, function: 6, len: 2, resource: "INTERNET" };

    const SUCCESS: [u8; 4] = [0, 0, 0, 1];

    /// What the unit was asked, in short: `state`, `on` and `off` for its diagnosis mode, else the
    /// coding service's request.
    fn request(member: &str, body: &[u8]) -> String {
        match member {
            "GetSessionState" => "state".to_owned(),
            "SetSessionState" if body.ends_with(&ACTIVE.to_le_bytes()) => "on".to_owned(),
            "SetSessionState" => "off".to_owned(),
            _ => hex(&body[8..]),
        }
    }

    /// A unit with the zones 2114, which has `10 00`, and 2131, which has `80`.
    struct FakeUnit {
        /// By the number of the function that writes the zone.
        zones: BTreeMap<u16, Vec<u8>>,
        in_diagnosis_mode: bool,
        connections: usize,
        asked: Vec<String>,
    }

    impl FakeUnit {
        fn new() -> Self {
            Self {
                zones: BTreeMap::from([(6, vec![0x10, 0]), (54, vec![0x80])]),
                in_diagnosis_mode: false,
                connections: 0,
                asked: Vec::new(),
            }
        }

        /// Does what is asked.
        fn answer(&mut self, member: &str, body: &[u8]) -> Answer {
            match &request(member, body)[..] {
                "state" => {
                    Answer::TwoInt32s(if self.in_diagnosis_mode { ACTIVE } else { INACTIVE }, OK)
                }
                mode @ ("on" | "off") => {
                    self.in_diagnosis_mode = mode == "on";
                    Answer::Int32(OK)
                }
                _ => match &body[8..] {
                    [0, function, 0, 0] => {
                        let zone = &self.zones[&u16::from(*function)];
                        Answer::Bytes([&zone[..], &SUCCESS].concat())
                    }
                    [0, 0, 0, function, content @ ..] => {
                        assert!(self.in_diagnosis_mode);
                        self.zones.insert(u16::from(*function), content.to_vec());
                        Answer::Bytes(SUCCESS.to_vec())
                    }
                    other => panic!("{other:02x?}"),
                },
            }
        }
    }

    /// The change of both zones to `90 00` and `00`.
    fn both() -> [ZoneChange; 2] {
        [
            ZoneChange { zone: 0x2114, old: vec![0x10, 0], new: vec![0x90, 0] },
            ZoneChange { zone: 0x2131, old: vec![0x80], new: vec![0] },
        ]
    }

    const CHECKS: [&str; 3] = ["00060000", "00360000", "state"];
    const WRITES: [&str; 2] = ["000000069000", "0000003600"];
    const READS_BACK: [&str; 2] = ["00060000", "00360000"];

    /// Makes the change [`both`]. `disturb` can answer instead of the unit, which does what it is
    /// asked only if it returns nothing; it gets the connection's number and the request.
    fn change(
        unit: FakeUnit,
        disturb: impl Fn(&mut FakeUnit, usize, &str) -> Option<Answer>,
    ) -> (Result<(), Error>, FakeUnit) {
        let unit = RefCell::new(unit);
        let connect = || {
            unit.borrow_mut().connections += 1;
            let connection = unit.borrow().connections;
            let (unit, disturb) = (&unit, &disturb);
            Ok(FakeBus::connect(move |member, body| {
                let mut unit = unit.borrow_mut();
                let request = request(member, body);
                unit.asked.push(request.clone());
                disturb(&mut unit, connection, &request)
                    .unwrap_or_else(|| unit.answer(member, body))
            }))
        };
        let result = Coding::connect(connect).unwrap().change(&both());
        (result, unit.into_inner())
    }

    /// Why a change wasn't begun, which has to be said.
    fn not_begun(result: Result<(), Error>) -> Error {
        let Err(err @ Error::NothingWritten(_)) = result else { panic!("{result:?}") };
        assert!(err.to_string().starts_with("nothing was written: "), "{err}");
        let Error::NothingWritten(why) = err else { unreachable!() };
        *why
    }

    fn read(answer: &[u8]) -> Result<Vec<u8>, Error> {
        let connect = || {
            Ok(FakeBus::connect(|member, body| {
                assert_eq!(request(member, body), "00060000");
                Answer::Bytes(answer.to_vec())
            }))
        };
        Coding::connect(connect).unwrap().read(INTERNET)
    }

    #[test]
    fn reads_the_zone() {
        assert_eq!(read(&[0x10, 0x00, 0, 0, 0, 1]).unwrap(), [0x10, 0x00]);
    }

    #[test]
    fn refuses_an_answer_that_is_no_zone() {
        // A failure, too few and too many bytes, and no result at all.
        for answer in [&[0x31, 0, 0, 0, 0][..], &[1, 0, 0, 0, 1], &[1, 2, 3, 0, 0, 0, 1], &[1]] {
            assert!(matches!(read(answer), Err(Error::Refused(_))), "{answer:?}");
        }
    }

    #[test]
    fn all_zones_are_checked_then_written_in_one_session_then_read_back() {
        let (result, unit) = change(FakeUnit::new(), |_, _, _| None);
        result.unwrap();
        let expected = [&CHECKS[..], &["on"], &WRITES, &["off"], &READS_BACK].concat();
        assert_eq!(unit.asked, expected);
        assert_eq!(unit.zones, BTreeMap::from([(6, vec![0x90, 0]), (54, vec![0])]));
    }

    #[test]
    fn one_unexpected_content_and_nothing_is_written() {
        let mut unit = FakeUnit::new();
        unit.zones.insert(54, vec![0x40]);
        let (result, unit) = change(unit, |_, _, _| None);
        assert!(
            matches!(not_begun(result), Error::Unexpected { zone: 0x2131, found } if found == [0x40])
        );
        assert_eq!(unit.asked, READS_BACK, "only read");
    }

    #[test]
    fn a_session_of_somebody_else_is_left_alone() {
        let unit = FakeUnit { in_diagnosis_mode: true, ..FakeUnit::new() };
        let (result, unit) = change(unit, |_, _, _| None);
        assert!(result.as_ref().unwrap_err().to_string().contains("diagnostic tool"));
        assert!(matches!(not_begun(result), Error::SessionActive));
        assert_eq!(unit.asked, CHECKS);
        assert!(unit.in_diagnosis_mode);
    }

    #[test]
    fn nothing_is_written_if_the_sessions_state_isnt_known() {
        for answer in [|| Answer::TwoInt32s(INACTIVE, 3), || Answer::Error, || Answer::Silence] {
            let (result, unit) =
                change(FakeUnit::new(), |_, _, request| (request == "state").then(answer));
            assert!(matches!(not_begun(result), Error::Session(3) | Error::Bus(_)));
            assert_eq!(unit.asked, CHECKS);
        }
    }

    #[test]
    fn nothing_is_written_without_diagnosis_mode() {
        let (result, unit) =
            change(FakeUnit::new(), |_, _, request| (request == "on").then_some(Answer::Int32(5)));
        assert!(matches!(not_begun(result), Error::Session(5)));
        assert_eq!(unit.asked, [&CHECKS[..], &["on"]].concat());
    }

    /// The unit enters the mode, but the answer is lost.
    fn lose_on(unit: &mut FakeUnit, request: &str) -> Option<Answer> {
        (request == "on").then(|| {
            unit.in_diagnosis_mode = true;
            Answer::Silence
        })
    }

    #[test]
    fn a_session_whose_beginning_was_not_answered_is_ended() {
        let (result, unit) = change(FakeUnit::new(), |unit, _, request| lose_on(unit, request));
        assert!(matches!(not_begun(result), Error::Bus(_)));
        assert_eq!(unit.asked, [&CHECKS[..], &["on", "off"]].concat());
        assert!(!unit.in_diagnosis_mode);
    }

    #[test]
    fn a_session_is_ended_over_a_new_connection_if_the_old_one_fails() {
        // From "on" or from "off" on, the first connection is dead.
        for (dead_from, asked) in [
            ("on", [&CHECKS[..], &["on", "off", "off"]].concat()),
            ("off", [&CHECKS[..], &["on"], &WRITES, &["off", "off"], &READS_BACK].concat()),
        ] {
            let (result, unit) = change(FakeUnit::new(), |unit, connection, request| {
                let is_dead = connection == 1 && [dead_from, "off"].contains(&request);
                is_dead.then(|| lose_on(unit, request).unwrap_or(Answer::Silence))
            });
            if dead_from == "off" {
                result.unwrap();
            } else {
                assert!(matches!(not_begun(result), Error::Bus(_)));
            }
            assert_eq!(unit.asked, asked);
            assert_eq!(unit.connections, 2);
            assert!(!unit.in_diagnosis_mode);
        }
    }

    #[test]
    fn a_session_that_cant_be_ended_is_always_said() {
        for answer in [|| Answer::Silence, || Answer::Error, || Answer::Int32(5)] {
            // The answer to "on" is lost, too.
            let (result, unit) = change(FakeUnit::new(), |unit, _, request| {
                lose_on(unit, request).or_else(|| (request == "off").then(answer))
            });
            assert!(matches!(not_begun(result), Error::SessionLeftOpen(_)));
            assert_eq!(unit.connections, 2);

            // All was written.
            let (result, _) =
                change(FakeUnit::new(), |_, _, request| (request == "off").then(answer));
            let Err(Error::Incomplete { problems, zones }) = result else { panic!("{result:?}") };
            assert!(matches!(problems[..], [Error::SessionLeftOpen(_)]));
            assert!(zones.iter().all(Outcome::is_as_wanted));
        }
    }

    #[test]
    fn after_a_failed_write_the_session_ends_and_every_zones_value_is_said() {
        for failure in [
            || Answer::Bytes(vec![0x72, 0, 0, 0, 0]),
            || Answer::Bytes(vec![0x72, 0, 0, 0, 1]),
            || Answer::Error,
            || Answer::Silence,
        ] {
            let (result, unit) =
                change(FakeUnit::new(), |_, _, request| (request == WRITES[1]).then(failure));
            let problem = result.unwrap_err().to_string();
            assert!(
                problem.ends_with(
                    ". Now zone 2114 has the new value 9000; zone 2131 has the old value 80"
                ),
                "{problem}"
            );
            assert!(!unit.in_diagnosis_mode);
        }

        // The first one fails: the second isn't tried.
        let (result, unit) = change(FakeUnit::new(), |_, _, request| {
            (request == WRITES[0]).then_some(Answer::Error)
        });
        assert!(result.is_err());
        let expected = [&CHECKS[..], &["on", WRITES[0], "off"], &READS_BACK].concat();
        assert_eq!(unit.asked, expected);
    }

    #[test]
    fn a_value_that_isnt_stored_is_noticed() {
        let (result, _) = change(FakeUnit::new(), |_, _, request| {
            (request == WRITES[0]).then(|| Answer::Bytes(SUCCESS.to_vec()))
        });
        let problem = result.unwrap_err().to_string();
        assert!(problem.starts_with("the unit doesn't report the new values. Now "), "{problem}");
        assert!(problem.contains("zone 2114 has the old value 1000"), "{problem}");
    }

    #[test]
    fn unknown_zones_and_lengths_are_not_asked_for() {
        for (zone, len) in [(0x2102, 1), (0x2114, 1), (0x2114, 3)] {
            let connect = || Ok(FakeBus::connect(|_, _| panic!("asked")));
            let change = ZoneChange { zone, old: vec![0; len], new: vec![1; len] };
            let result = Coding::connect(connect).unwrap().change(&[both()[0].clone(), change]);
            assert!(matches!(not_begun(result), Error::NoSuchZone(_)));
        }
    }
}
