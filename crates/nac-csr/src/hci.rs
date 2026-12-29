//! The Bluetooth controller behind HCI: commands from the host, events back.
//!
//! The controller is idle and alone: it keeps what the host configures (name, class of device,
//! scan modes), answers the configuration and information commands as a CSR controller of the
//! chip's generation does, inquires without finding anyone, and pages in vain (no phone is in
//! range, none is paired). Each HCI packet here is as BCSP carries it, without an H4 indicator:
//! a command is opcode, length, parameters; an event is code, length, parameters.
//!
//! A real radio could later stand behind the same interface: the commands that would reach
//! the air (inquiry, connection, name request) are the few that produce delayed events.

use std::fmt;
use std::time::{Duration, Instant};

use crate::accmd::{self, Accmd};

/// Event codes.
mod event {
    pub const INQUIRY_COMPLETE: u8 = 0x01;
    pub const CONNECTION_COMPLETE: u8 = 0x03;
    pub const REMOTE_NAME_REQUEST_COMPLETE: u8 = 0x07;
    pub const COMMAND_COMPLETE: u8 = 0x0E;
    pub const COMMAND_STATUS: u8 = 0x0F;
}

/// Error codes (Core specification, volume 1 part F).
mod error {
    pub const SUCCESS: u8 = 0x00;
    pub const UNKNOWN_COMMAND: u8 = 0x01;
    pub const UNKNOWN_CONNECTION: u8 = 0x02;
    pub const HARDWARE_FAILURE: u8 = 0x03;
    pub const PAGE_TIMEOUT: u8 = 0x04;
    pub const INVALID_PARAMETERS: u8 = 0x12;
}

/// Opcodes of the commands the controller knows by name.
mod opcode {
    pub const INQUIRY: u16 = 0x0401;
    pub const INQUIRY_CANCEL: u16 = 0x0402;
    pub const CREATE_CONNECTION: u16 = 0x0405;
    pub const REMOTE_NAME_REQUEST: u16 = 0x0419;
    pub const RESET: u16 = 0x0C03;
    pub const READ_STORED_LINK_KEY: u16 = 0x0C0D;
    pub const DELETE_STORED_LINK_KEY: u16 = 0x0C12;
    pub const WRITE_LOCAL_NAME: u16 = 0x0C13;
    pub const READ_LOCAL_NAME: u16 = 0x0C14;
    pub const READ_PAGE_TIMEOUT: u16 = 0x0C17;
    pub const WRITE_PAGE_TIMEOUT: u16 = 0x0C18;
    pub const READ_SCAN_ENABLE: u16 = 0x0C19;
    pub const WRITE_SCAN_ENABLE: u16 = 0x0C1A;
    pub const READ_CLASS_OF_DEVICE: u16 = 0x0C23;
    pub const WRITE_CLASS_OF_DEVICE: u16 = 0x0C24;
    pub const READ_VOICE_SETTING: u16 = 0x0C25;
    pub const READ_NUMBER_OF_SUPPORTED_IAC: u16 = 0x0C38;
    pub const READ_CURRENT_IAC_LAP: u16 = 0x0C39;
    pub const READ_INQUIRY_MODE: u16 = 0x0C44;
    pub const WRITE_INQUIRY_MODE: u16 = 0x0C45;
    pub const READ_EXTENDED_INQUIRY_RESPONSE: u16 = 0x0C51;
    pub const WRITE_EXTENDED_INQUIRY_RESPONSE: u16 = 0x0C52;
    pub const READ_SIMPLE_PAIRING_MODE: u16 = 0x0C55;
    pub const WRITE_SIMPLE_PAIRING_MODE: u16 = 0x0C56;
    pub const READ_LOCAL_OOB_DATA: u16 = 0x0C57;
    pub const READ_INQUIRY_RESPONSE_TX_POWER: u16 = 0x0C58;
    pub const READ_LE_HOST_SUPPORT: u16 = 0x0C6C;
    pub const READ_LOCAL_VERSION: u16 = 0x1001;
    pub const READ_LOCAL_COMMANDS: u16 = 0x1002;
    pub const READ_LOCAL_FEATURES: u16 = 0x1003;
    pub const READ_LOCAL_EXTENDED_FEATURES: u16 = 0x1004;
    pub const READ_BUFFER_SIZE: u16 = 0x1005;
    pub const READ_BD_ADDR: u16 = 0x1009;
    pub const LE_READ_BUFFER_SIZE: u16 = 0x2002;
    pub const LE_READ_LOCAL_FEATURES: u16 = 0x2003;
    pub const LE_READ_ADVERTISING_TX_POWER: u16 = 0x2007;
    pub const LE_READ_WHITE_LIST_SIZE: u16 = 0x200F;
    pub const LE_RAND: u16 = 0x2018;
    pub const LE_READ_SUPPORTED_STATES: u16 = 0x201C;
}

/// Opcode group fields.
mod group {
    pub const LINK_CONTROL: u16 = 0x01;
    pub const LINK_POLICY: u16 = 0x02;
    pub const STATUS: u16 = 0x05;
}

/// The longest local name.
const NAME_LENGTH: usize = 248;
/// An inquiry's length unit.
const INQUIRY_UNIT: Duration = Duration::from_millis(1280);
/// The page timeout after a reset: 0x2000 slots of 625 µs, 5.12 s.
const DEFAULT_PAGE_TIMEOUT: u16 = 0x2000;
const SLOT: Duration = Duration::from_micros(625);
/// The general inquiry access code.
const GIAC: [u8; 3] = [0x33, 0x8B, 0x9E];

/// What the controller is, as it reports itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    pub hci_version: u8,
    pub hci_revision: u16,
    pub lmp_version: u8,
    pub manufacturer: u16,
    pub lmp_subversion: u16,
    /// LMP feature page 0.
    pub features: [u8; 8],
}

/// The controller.
#[derive(Debug)]
pub struct Controller {
    address: [u8; 6],
    version: Version,
    settings: Settings,
    accmd: Accmd,
    /// Events due later, in the order they were scheduled.
    scheduled: Vec<(Instant, Vec<u8>)>,
}

/// What the host configures; a reset restores the defaults.
#[derive(Clone, Debug)]
struct Settings {
    name: Vec<u8>,
    class_of_device: [u8; 3],
    scan_enable: u8,
    page_timeout: u16,
    inquiry_mode: u8,
    simple_pairing: u8,
    extended_inquiry_response: (u8, Vec<u8>),
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            name: Vec::new(),
            class_of_device: [0; 3],
            scan_enable: 0,
            page_timeout: DEFAULT_PAGE_TIMEOUT,
            inquiry_mode: 0,
            simple_pairing: 0,
            extended_inquiry_response: (0, Vec::new()),
        }
    }
}

impl Controller {
    /// A controller with the public device address `address` (as written, most significant
    /// byte first).
    pub fn new(address: [u8; 6], version: Version) -> Self {
        Self {
            address,
            version,
            settings: Settings::default(),
            accmd: Accmd::new(),
            scheduled: Vec::new(),
        }
    }

    /// Whether other devices find the controller (inquiry scan) and can connect (page scan).
    pub fn scan_enable(&self) -> u8 {
        self.settings.scan_enable
    }

    /// The local name the host set.
    pub fn name(&self) -> String {
        String::from_utf8_lossy(&self.settings.name).into_owned()
    }

    /// Forgets the host's settings and what was under way, as a reset of the core does.
    pub fn reset(&mut self) {
        self.settings = Settings::default();
        self.accmd.reset();
        self.scheduled.clear();
    }

    /// Resets the audio subsystem's ACCMD state (when its relay is disabled).
    pub fn reset_audio(&mut self) {
        self.accmd.reset();
    }

    /// Handles a command; returns the events to send now.
    pub fn command(&mut self, packet: &[u8], now: Instant) -> Vec<Vec<u8>> {
        let Some(command) = Command::parse(packet) else { return Vec::new() };
        if command.opcode == accmd::HCI_VENDOR_COMMAND && Accmd::is_channel(command.parameters) {
            return self.accmd.command(command.parameters).into_iter().collect();
        }
        match self.answer(&command, now) {
            Answer::Complete(parameters) => vec![complete(command.opcode, &parameters)],
            Answer::Status(status) => vec![command_status(command.opcode, status)],
        }
    }

    /// When the next delayed event is due.
    pub fn deadline(&self) -> Option<Instant> {
        self.scheduled.iter().map(|(due, _)| *due).min()
    }

    /// The delayed events due by `now`.
    pub fn timer(&mut self, now: Instant) -> Vec<Vec<u8>> {
        let (due, later) = self.scheduled.drain(..).partition(|(at, _)| *at <= now);
        self.scheduled = later;
        due.into_iter().map(|(_, event)| event).collect()
    }

    fn answer(&mut self, command: &Command, now: Instant) -> Answer {
        let p = command.parameters;
        let settings = &mut self.settings;
        let ok = |parameters: &[&[u8]]| {
            Answer::Complete([&[error::SUCCESS][..], &parameters.concat()].concat())
        };
        match command.opcode {
            opcode::RESET => {
                self.reset();
                ok(&[])
            }
            opcode::INQUIRY => {
                let [_, _, _, length, _] = p else {
                    return Answer::Status(error::INVALID_PARAMETERS);
                };
                let done = event(event::INQUIRY_COMPLETE, &[error::SUCCESS]);
                self.scheduled.push((now + INQUIRY_UNIT * u32::from(*length), done));
                Answer::Status(error::SUCCESS)
            }
            opcode::INQUIRY_CANCEL => {
                self.scheduled.retain(|(_, event)| event[0] != event::INQUIRY_COMPLETE);
                ok(&[])
            }
            opcode::CREATE_CONNECTION => {
                let Some(address) = p.get(..6) else {
                    return Answer::Status(error::INVALID_PARAMETERS);
                };
                // Nobody answers the page: it times out.
                let failed = [&[error::PAGE_TIMEOUT, 0, 0][..], address, &[0x01, 0x00]].concat();
                let timeout = SLOT * u32::from(settings.page_timeout);
                self.scheduled.push((now + timeout, event(event::CONNECTION_COMPLETE, &failed)));
                Answer::Status(error::SUCCESS)
            }
            opcode::REMOTE_NAME_REQUEST => {
                let Some(address) = p.get(..6) else {
                    return Answer::Status(error::INVALID_PARAMETERS);
                };
                let failed = [&[error::PAGE_TIMEOUT][..], address, &[0; NAME_LENGTH]].concat();
                let timeout = SLOT * u32::from(settings.page_timeout);
                self.scheduled
                    .push((now + timeout, event(event::REMOTE_NAME_REQUEST_COMPLETE, &failed)));
                Answer::Status(error::SUCCESS)
            }
            opcode::READ_STORED_LINK_KEY => ok(&[&8u16.to_le_bytes(), &0u16.to_le_bytes()]),
            opcode::DELETE_STORED_LINK_KEY => ok(&[&0u16.to_le_bytes()]),
            opcode::WRITE_LOCAL_NAME => {
                let name = &p[..p.len().min(NAME_LENGTH)];
                settings.name =
                    name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())].to_vec();
                ok(&[])
            }
            opcode::READ_LOCAL_NAME => {
                let mut name = settings.name.clone();
                name.resize(NAME_LENGTH, 0);
                ok(&[&name])
            }
            opcode::READ_PAGE_TIMEOUT => ok(&[&settings.page_timeout.to_le_bytes()]),
            opcode::WRITE_PAGE_TIMEOUT => match p {
                [low, high] => {
                    settings.page_timeout = u16::from_le_bytes([*low, *high]);
                    ok(&[])
                }
                _ => Answer::Complete(vec![error::INVALID_PARAMETERS]),
            },
            opcode::READ_SCAN_ENABLE => ok(&[&[settings.scan_enable]]),
            opcode::WRITE_SCAN_ENABLE => match p {
                [mode @ 0..=3] => {
                    settings.scan_enable = *mode;
                    ok(&[])
                }
                _ => Answer::Complete(vec![error::INVALID_PARAMETERS]),
            },
            opcode::READ_CLASS_OF_DEVICE => ok(&[&settings.class_of_device]),
            opcode::WRITE_CLASS_OF_DEVICE => match p {
                [a, b, c] => {
                    settings.class_of_device = [*a, *b, *c];
                    ok(&[])
                }
                _ => Answer::Complete(vec![error::INVALID_PARAMETERS]),
            },
            opcode::READ_VOICE_SETTING => ok(&[&0x0060u16.to_le_bytes()]),
            opcode::READ_NUMBER_OF_SUPPORTED_IAC => ok(&[&[1]]),
            opcode::READ_CURRENT_IAC_LAP => ok(&[&[1], &GIAC]),
            opcode::READ_INQUIRY_MODE => ok(&[&[settings.inquiry_mode]]),
            opcode::WRITE_INQUIRY_MODE => {
                settings.inquiry_mode = p.first().copied().unwrap_or(0);
                ok(&[])
            }
            opcode::READ_EXTENDED_INQUIRY_RESPONSE => {
                let (fec, data) = &settings.extended_inquiry_response;
                let mut data = data.clone();
                data.resize(240, 0);
                ok(&[&[*fec], &data])
            }
            opcode::WRITE_EXTENDED_INQUIRY_RESPONSE => {
                if let [fec, data @ ..] = p {
                    settings.extended_inquiry_response = (*fec, data.to_vec());
                }
                ok(&[])
            }
            opcode::READ_SIMPLE_PAIRING_MODE => ok(&[&[settings.simple_pairing]]),
            opcode::WRITE_SIMPLE_PAIRING_MODE => {
                settings.simple_pairing = p.first().copied().unwrap_or(0);
                ok(&[])
            }
            opcode::READ_LOCAL_OOB_DATA => ok(&[&[0; 32]]),
            opcode::READ_INQUIRY_RESPONSE_TX_POWER => ok(&[&[0]]),
            opcode::READ_LE_HOST_SUPPORT => ok(&[&[0, 0]]),
            opcode::READ_LOCAL_VERSION => {
                let v = &self.version;
                ok(&[
                    &[v.hci_version],
                    &v.hci_revision.to_le_bytes(),
                    &[v.lmp_version],
                    &v.manufacturer.to_le_bytes(),
                    &v.lmp_subversion.to_le_bytes(),
                ])
            }
            opcode::READ_LOCAL_COMMANDS => ok(&[&supported_commands()]),
            opcode::READ_LOCAL_FEATURES => ok(&[&self.version.features]),
            opcode::READ_LOCAL_EXTENDED_FEATURES => {
                let page = p.first().copied().unwrap_or(0);
                let features = match page {
                    0 => self.version.features,
                    // Host features: the host's own Secure Simple Pairing setting.
                    1 => [settings.simple_pairing & 1, 0, 0, 0, 0, 0, 0, 0],
                    _ => [0; 8],
                };
                ok(&[&[page, 1], &features])
            }
            opcode::READ_BUFFER_SIZE => {
                // ACL: 1021 bytes, 8 packets; SCO: 48 bytes, 8 packets.
                ok(&[&1021u16.to_le_bytes(), &[48], &8u16.to_le_bytes(), &8u16.to_le_bytes()])
            }
            opcode::READ_BD_ADDR => {
                let mut address = self.address;
                address.reverse();
                ok(&[&address])
            }
            opcode::LE_READ_BUFFER_SIZE => ok(&[&27u16.to_le_bytes(), &[8]]),
            opcode::LE_READ_LOCAL_FEATURES => ok(&[&[0x01, 0, 0, 0, 0, 0, 0, 0]]),
            opcode::LE_READ_ADVERTISING_TX_POWER => ok(&[&[0]]),
            opcode::LE_READ_WHITE_LIST_SIZE => ok(&[&[8]]),
            opcode::LE_RAND => {
                let mut random = [0; 8];
                match getrandom::fill(&mut random) {
                    Ok(()) => ok(&[&random]),
                    Err(_) => Answer::Complete(vec![error::HARDWARE_FAILURE]),
                }
            }
            opcode::LE_READ_SUPPORTED_STATES => ok(&[&[0xFF, 0xFF, 0xFF, 0x1F, 0, 0, 0, 0]]),
            // The remaining settings: accepted as they are written.
            other if is_plain_setting(other) => ok(&[]),
            other => match other >> 10 {
                // Commands that name a connection: there is none.
                group::LINK_CONTROL | group::LINK_POLICY => {
                    Answer::Status(error::UNKNOWN_CONNECTION)
                }
                group::STATUS => Answer::Complete(vec![error::UNKNOWN_CONNECTION]),
                // Vendor commands (CSR's go through BCCMD instead) and the rest.
                _ => Answer::Complete(vec![error::UNKNOWN_COMMAND]),
            },
        }
    }
}

/// How a command is answered.
enum Answer {
    /// Command Complete with these return parameters (status first).
    Complete(Vec<u8>),
    /// Command Status with this status (the result follows in its own event, if any).
    Status(u8),
}

/// Whether a command only sets something the controller accepts without keeping (event masks,
/// filters, timeouts, scan activities, policies, LE advertising and scanning).
fn is_plain_setting(opcode: u16) -> bool {
    const WRITES: &[u16] = &[
        0x0C01, // Set Event Mask
        0x0C05, // Set Event Filter
        0x0C16, // Write Connection Accept Timeout
        0x0C1C, // Write Page Scan Activity
        0x0C1E, // Write Inquiry Scan Activity
        0x0C20, // Write Authentication Enable
        0x0C26, // Write Voice Setting
        0x0C31, // Set Controller To Host Flow Control
        0x0C33, // Host Buffer Size
        0x0C3A, // Write Current IAC LAP
        0x0C43, // Write Inquiry Scan Type
        0x0C47, // Write Page Scan Type
        0x0C59, // Write Inquiry Transmit Power Level
        0x0C5B, // Write Default Erroneous Data Reporting
        0x0C63, // Set Event Mask Page 2
        0x0C6D, // Write LE Host Support
        0x0C7A, // Write Secure Connections Host Support
        0x080F, // Write Default Link Policy Settings
        0x2001, // LE Set Event Mask
        0x2005, // LE Set Random Address
        0x2006, // LE Set Advertising Parameters
        0x2008, // LE Set Advertising Data
        0x2009, // LE Set Scan Response Data
        0x200A, // LE Set Advertise Enable
        0x200B, // LE Set Scan Parameters
        0x200C, // LE Set Scan Enable
        0x2010, // LE Clear White List
    ];
    WRITES.contains(&opcode)
}

/// The Supported Commands bitmap: everything up to Bluetooth 4.0 (octets 0-31), as the chip's
/// controller generation provides; the commands it can't carry out without a peer fail at run
/// time instead.
fn supported_commands() -> [u8; 64] {
    let mut map = [0; 64];
    map[..32].fill(0xFF);
    map
}

/// The event a controller sends when it is ready for commands: a Command Complete for no command
/// (opcode 0), granting one.
pub fn ready() -> Vec<u8> {
    complete(0x0000, &[])
}

/// A Command Complete event.
fn complete(opcode: u16, parameters: &[u8]) -> Vec<u8> {
    event(event::COMMAND_COMPLETE, &[&[1][..], &opcode.to_le_bytes(), parameters].concat())
}

/// A Command Status event.
fn command_status(opcode: u16, status: u8) -> Vec<u8> {
    event(event::COMMAND_STATUS, &[&[status, 1][..], &opcode.to_le_bytes()].concat())
}

fn event(code: u8, parameters: &[u8]) -> Vec<u8> {
    let length = u8::try_from(parameters.len()).expect("an event's parameters fit 255 bytes");
    [&[code, length][..], parameters].concat()
}

/// A command packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command<'a> {
    pub opcode: u16,
    pub parameters: &'a [u8],
}

impl<'a> Command<'a> {
    pub fn parse(packet: &'a [u8]) -> Option<Self> {
        let [low, high, length, parameters @ ..] = packet else { return None };
        (parameters.len() == usize::from(*length))
            .then(|| Self { opcode: u16::from_le_bytes([*low, *high]), parameters })
    }
}

impl fmt::Display for Command<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.opcode == accmd::HCI_VENDOR_COMMAND && Accmd::is_channel(self.parameters) {
            return write!(f, "{}", accmd::Describe(self.parameters));
        }
        write!(
            f,
            "HCI command {:#06x} (OGF {:#04x}, OCF {:#05x})",
            self.opcode,
            self.opcode >> 10,
            self.opcode & 0x3FF
        )?;
        self.parameters.iter().try_for_each(|byte| write!(f, " {byte:02x}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VERSION: Version = Version {
        hci_version: 6,
        hci_revision: 0x1234,
        lmp_version: 6,
        manufacturer: 10,
        lmp_subversion: 0x5678,
        features: [0xFF, 0xFF, 0x8F, 0xFE, 0xDB, 0xFF, 0x5B, 0x87],
    };

    fn controller() -> Controller {
        Controller::new([0x00, 0x02, 0x5B, 0x01, 0x02, 0x03], VERSION)
    }

    fn command(opcode: u16, parameters: &[u8]) -> Vec<u8> {
        [&opcode.to_le_bytes()[..], &[parameters.len() as u8], parameters].concat()
    }

    /// The return parameters of the one Command Complete `opcode` got.
    fn returned(controller: &mut Controller, opcode: u16, parameters: &[u8]) -> Vec<u8> {
        let events = controller.command(&command(opcode, parameters), Instant::now());
        let [event] = &events[..] else { panic!("{events:?}") };
        assert_eq!(event[..2], [event::COMMAND_COMPLETE, (event.len() - 2) as u8]);
        assert_eq!(event[2..5], [1, opcode as u8, (opcode >> 8) as u8]);
        event[5..].to_vec()
    }

    #[test]
    fn the_address_and_version_are_reported() {
        let mut controller = controller();
        assert_eq!(
            returned(&mut controller, opcode::READ_BD_ADDR, &[]),
            [0, 0x03, 0x02, 0x01, 0x5B, 0x02, 0x00]
        );
        assert_eq!(
            returned(&mut controller, opcode::READ_LOCAL_VERSION, &[]),
            [0, 6, 0x34, 0x12, 6, 10, 0, 0x78, 0x56]
        );
        assert_eq!(
            returned(&mut controller, opcode::READ_BUFFER_SIZE, &[]),
            [0, 0xFD, 0x03, 48, 8, 0, 8, 0]
        );
    }

    #[test]
    fn settings_are_kept_until_a_reset() {
        let mut controller = controller();
        let mut name = b"NAC".to_vec();
        name.resize(NAME_LENGTH, 0);
        assert_eq!(returned(&mut controller, opcode::WRITE_LOCAL_NAME, &name), [0]);
        assert_eq!(returned(&mut controller, opcode::WRITE_SCAN_ENABLE, &[3]), [0]);
        assert_eq!(controller.name(), "NAC");
        assert_eq!(controller.scan_enable(), 3);
        assert_eq!(returned(&mut controller, opcode::READ_LOCAL_NAME, &[])[1..4], *b"NAC");
        assert_eq!(returned(&mut controller, opcode::READ_SCAN_ENABLE, &[]), [0, 3]);
        returned(&mut controller, opcode::RESET, &[]);
        assert_eq!(returned(&mut controller, opcode::READ_SCAN_ENABLE, &[]), [0, 0]);
    }

    #[test]
    fn an_inquiry_finds_nobody() {
        let mut controller = controller();
        let start = Instant::now();
        let status =
            controller.command(&command(opcode::INQUIRY, &[0x33, 0x8B, 0x9E, 4, 0]), start);
        assert_eq!(status, [vec![event::COMMAND_STATUS, 4, 0, 1, 0x01, 0x04]]);
        assert_eq!(controller.deadline(), Some(start + INQUIRY_UNIT * 4));
        assert!(controller.timer(start + INQUIRY_UNIT).is_empty());
        assert_eq!(
            controller.timer(start + INQUIRY_UNIT * 4),
            [vec![event::INQUIRY_COMPLETE, 1, 0]]
        );
        assert_eq!(controller.deadline(), None);
    }

    #[test]
    fn a_page_times_out() {
        let mut controller = controller();
        let start = Instant::now();
        let address = [1, 2, 3, 4, 5, 6];
        let parameters = [&address[..], &[0x18, 0xCC, 0x01, 0x00, 0x00, 0x00, 0x01]].concat();
        controller.command(&command(opcode::CREATE_CONNECTION, &parameters), start);
        let due = controller.deadline().unwrap();
        assert_eq!(due - start, Duration::from_millis(5120));
        let [event] = &controller.timer(due)[..] else { panic!() };
        assert_eq!(event[..5], [event::CONNECTION_COMPLETE, 11, error::PAGE_TIMEOUT, 0, 0]);
        assert_eq!(event[5..11], address);
    }

    #[test]
    fn commands_for_connections_and_unknown_ones_fail() {
        let mut controller = controller();
        let disconnect = controller.command(&command(0x0406, &[1, 0, 0x13]), Instant::now());
        assert_eq!(
            disconnect,
            [vec![event::COMMAND_STATUS, 4, error::UNKNOWN_CONNECTION, 1, 0x06, 0x04]]
        );
        assert_eq!(returned(&mut controller, 0xFC00, &[]), [error::UNKNOWN_COMMAND]);
        let accmd = controller.command(
            &command(accmd::HCI_VENDOR_COMMAND, &[0xD5, 0x99, 0x00, 0x00, 0x00, 0x03, 0x00]),
            Instant::now(),
        );
        assert_eq!(accmd, [vec![0xFF, 9, 0xD5, 0x03, 0x40, 2, 0, 3, 0, 1, 0]]);
        assert_eq!(
            returned(&mut controller, 0x0C01, &[0xFF; 8]),
            [0],
            "Set Event Mask is accepted"
        );
        assert!(controller.command(&[0x03, 0x0C, 5], Instant::now()).is_empty(), "malformed");
    }
}
