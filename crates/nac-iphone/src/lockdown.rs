//! lockdown: the iPhone's service that pairs it with a host and starts its other services.
//!
//! Its messages are XML property lists, each after its length (a big-endian `u32`). The bridge
//! pairs if it has to, opens a session as the paired host, and has the iPhone start the service
//! that carries iAP2 with a car, `com.apple.carkit.service`.

use std::io;
use std::time::{Duration, Instant};

use nac_link::Deadline;
use plist::{Dictionary, Value};

use crate::pairing::{Pairing, PairingStore};
use crate::tls::TlsStream;
use crate::usbmux::{Mux, MuxStream};
use crate::{FOREVER, Progress, User};

const PORT: u16 = 62078;
const CARKIT: &str = "com.apple.carkit.service";
const LABEL: &str = "nactwin";
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);
/// How often the iPhone is asked whether its user has unlocked it and agreed to trust this computer.
const TRUST_INTERVAL: Duration = Duration::from_secs(1);
const MAX_MESSAGE: usize = 1 << 20;

/// What lockdown answers when it doesn't know the host or its keys: the iPhone has forgotten the
/// pairing.
const UNKNOWN_HOST: [&str; 2] = ["InvalidHostID", "InvalidPairRecord"];
/// It wants to be unlocked first.
const LOCKED: &str = "PasswordProtected";
/// Its user hasn't answered whether to trust this computer.
const NOT_ANSWERED: &str = "PairingDialogResponsePending";
const NOT_TRUSTED: &str = "UserDeniedPairing";
const UNLOCK: &str = "Unlock the iPhone to use it with the head unit.";

/// What the iPhone reported instead of doing what it was asked.
#[derive(Debug, thiserror::Error)]
pub enum LockdownError {
    #[error("the iPhone's owner chose not to trust this computer")]
    Denied,
    #[error("the iPhone refused {request}: {error}")]
    Refused { request: &'static str, error: String },
    #[error("the iPhone's answer to {0} makes no sense")]
    Answer(&'static str),
    #[error("talking to the iPhone: {0}")]
    Io(#[from] io::Error),
}

/// iAP2 with the iPhone, as a byte stream.
pub struct CarKit {
    service: Channel,
    /// The service lives as long as the session that started it.
    _session: Session,
}

impl CarKit {
    /// Opens it on the iPhone of this serial number, pairing with it first if need be. That waits
    /// for the iPhone's user.
    pub fn open(
        mux: &Mux,
        serial: &str,
        pairings: &PairingStore,
        user: User<'_>,
    ) -> Result<Self, LockdownError> {
        if let Some(pairing) = pairings.load(serial) {
            match Self::start(mux, &pairing, user) {
                Err(LockdownError::Refused { error, .. }) if UNKNOWN_HOST.contains(&&*error) => {
                    log::info!("iPhone: it doesn't know this computer any more, pairing again");
                }
                carkit => return carkit,
            }
        }
        let pairing = pair(mux, user)?;
        pairings.save(serial, &pairing)?;
        Self::start(mux, &pairing, user)
    }

    /// Has the iPhone start the service for the host of `pairing`, once it is unlocked.
    fn start(mux: &Mux, pairing: &Pairing, user: User<'_>) -> Result<Self, LockdownError> {
        wait_for_user(&[LOCKED], UNLOCK, user, || {
            let mut session = Session::start(mux, pairing)?;
            let service = session.start_service(mux, CARKIT, pairing)?;
            Ok(Self { service, _session: session })
        })
    }

    pub fn send(&self, bytes: &[u8]) -> io::Result<()> {
        self.service.send(bytes)
    }

    /// What the iPhone sent next: `None` if nothing came within `timeout`, nothing at all once it
    /// has closed the connection.
    pub fn receive(&self, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        self.service.receive(timeout)
    }
}

/// A connection to a service, encrypted or not.
enum Channel {
    Plain(MuxStream),
    Tls(Box<TlsStream>),
}

impl Channel {
    fn send(&self, bytes: &[u8]) -> io::Result<()> {
        match self {
            Self::Plain(stream) => stream.send(bytes),
            Self::Tls(stream) => stream.send(bytes),
        }
    }

    fn receive(&self, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        match self {
            Self::Plain(stream) => stream.receive(timeout),
            Self::Tls(stream) => stream.receive(timeout),
        }
    }
}

/// A conversation with lockdown.
struct Session {
    channel: Channel,
    received: Vec<u8>,
}

impl Session {
    fn connect(mux: &Mux) -> io::Result<Self> {
        Ok(Self { channel: Channel::Plain(mux.connect(PORT)?), received: Vec::new() })
    }

    /// A session as the host of `pairing`.
    fn start(mux: &Mux, pairing: &Pairing) -> Result<Self, LockdownError> {
        const REQUEST: &str = "StartSession";
        let mut session = Self::connect(mux)?;
        let answer = session.ask(
            REQUEST,
            [("HostID", pairing.host_id.clone()), ("SystemBUID", pairing.system_buid.clone())],
        )?;
        if flag(&answer, "EnableSessionSSL") {
            session.channel = match session.channel {
                Channel::Plain(stream) => Channel::Tls(TlsStream::open(stream, pairing)?.into()),
                tls => tls,
            };
        }
        Ok(session)
    }

    fn start_service(
        &mut self,
        mux: &Mux,
        service: &str,
        pairing: &Pairing,
    ) -> Result<Channel, LockdownError> {
        const REQUEST: &str = "StartService";
        let answer = self.ask(REQUEST, [("Service", service)])?;
        let port = answer.get("Port").and_then(Value::as_unsigned_integer);
        let port = port.and_then(|port| u16::try_from(port).ok());
        let stream = mux.connect(port.ok_or(LockdownError::Answer(REQUEST))?)?;
        if flag(&answer, "EnableServiceSSL") {
            Ok(Channel::Tls(TlsStream::open(stream, pairing)?.into()))
        } else {
            Ok(Channel::Plain(stream))
        }
    }

    /// Sends a request and returns the answer, unless that is an error.
    fn ask<V: Into<Value>>(
        &mut self,
        request: &'static str,
        fields: impl IntoIterator<Item = (&'static str, V)>,
    ) -> Result<Dictionary, LockdownError> {
        let mut message = Dictionary::new();
        message.insert("Label".into(), LABEL.into());
        message.insert("Request".into(), request.into());
        message.extend(fields.into_iter().map(|(name, value)| (name.to_owned(), value.into())));
        let mut xml = Vec::new();
        Value::from(message).to_writer_xml(&mut xml).map_err(|_| LockdownError::Answer(request))?;
        self.channel.send(&[&(xml.len() as u32).to_be_bytes()[..], &xml].concat())?;
        let answer = Value::from_reader_xml(&self.message()?[..])
            .ok()
            .and_then(Value::into_dictionary)
            .ok_or(LockdownError::Answer(request))?;
        match answer.get("Error") {
            None => Ok(answer),
            Some(error) => {
                let error = match error.as_string() {
                    Some(error) => error.to_owned(),
                    None => format!("{error:?}"),
                };
                Err(LockdownError::Refused { request, error })
            }
        }
    }

    /// The next message, without its length.
    fn message(&mut self) -> io::Result<Vec<u8>> {
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        loop {
            if let Some((length, rest)) = self.received.split_first_chunk::<4>() {
                let length = u32::from_be_bytes(*length) as usize;
                if length > MAX_MESSAGE {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                if rest.len() >= length {
                    let message = rest[..length].to_vec();
                    self.received.drain(..4 + length);
                    return Ok(message);
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match self.channel.receive(left)? {
                None => return Err(io::ErrorKind::TimedOut.into()),
                Some(data) if data.is_empty() => return Err(io::ErrorKind::UnexpectedEof.into()),
                Some(data) => self.received.extend(data),
            }
        }
    }
}

/// Pairs with the iPhone: its user has to unlock it and agree.
fn pair(mux: &Mux, user: User<'_>) -> Result<Pairing, LockdownError> {
    const REQUEST: &str = "Pair";
    let (mut session, answer) = wait_for_user(&[LOCKED], UNLOCK, user, || {
        let mut session = Session::connect(mux)?;
        let answer = session.ask("GetValue", [("Key", "DevicePublicKey")])?;
        Ok((session, answer))
    })?;
    let key = answer.get("Value").and_then(Value::as_data);
    let pairing = Pairing::new(key.ok_or(LockdownError::Answer("GetValue"))?)?;
    // The iPhone names the host it asks its user about by this; older ones don't know it.
    let host =
        [("Key", Value::from("UntrustedHostBUID")), ("Value", pairing.system_buid.clone().into())];
    match session.ask("SetValue", host) {
        Ok(_) | Err(LockdownError::Refused { .. }) => {}
        Err(err) => return Err(err),
    }
    let record = Dictionary::from_iter([
        ("HostID", Value::from(pairing.host_id.clone())),
        ("SystemBUID", pairing.system_buid.clone().into()),
        ("RootCertificate", Value::Data(pairing.root_certificate.clone().into())),
        ("HostCertificate", Value::Data(pairing.host_certificate.clone().into())),
        ("DeviceCertificate", Value::Data(pairing.device_certificate.clone().into())),
    ]);
    let options = Dictionary::from_iter([("ExtendedPairingErrors", true)]);
    let mut session = Some(session);
    let what = "Unlock the iPhone and tap Trust to use it with the head unit.";
    let answer = wait_for_user(&[NOT_ANSWERED, LOCKED], what, user, || {
        // The iPhone may close the conversation that asked.
        let mut session = session.take().map_or_else(|| Session::connect(mux), Ok)?;
        session.ask(
            REQUEST,
            [
                ("PairRecord", Value::from(record.clone())),
                ("PairingOptions", options.clone().into()),
                ("ProtocolVersion", "2".into()),
            ],
        )
    });
    match answer {
        Ok(_) => Ok(pairing),
        Err(LockdownError::Refused { error, .. }) if error == NOT_TRUSTED => {
            Err(LockdownError::Denied)
        }
        Err(err) => Err(err),
    }
}

/// Repeats `attempt` while the iPhone refuses it for one of the `pending` reasons, which are its
/// user's to settle by doing `what`, however long that takes.
fn wait_for_user<T>(
    pending: &[&str],
    what: &'static str,
    user: User<'_>,
    mut attempt: impl FnMut() -> Result<T, LockdownError>,
) -> Result<T, LockdownError> {
    let User { stop, tell } = user;
    let deadline = Deadline::after(FOREVER).with_stop(stop);
    let mut asked = false;
    loop {
        match attempt() {
            Err(LockdownError::Refused { error, .. }) if pending.contains(&&*error) => {}
            result => {
                if asked {
                    tell(Progress::Connecting);
                }
                return result;
            }
        }
        if !asked {
            log::info!("iPhone: waiting for its user: {what}");
            tell(Progress::WaitsForUser(what));
            asked = true;
        }
        deadline.sleep(TRUST_INTERVAL)?;
    }
}

fn flag(answer: &Dictionary, name: &str) -> bool {
    answer.get(name).and_then(Value::as_boolean).unwrap_or(false)
}
