//! The VUC link: how the vehicle (the host) and the emulated VUC (in the guest) talk.
//!
//! The link is a byte stream (a virtio serial port in the guest, a TCP connection on the host)
//! carrying text lines, one message each, framed by [`nac_link`]. A line is a keyword and its
//! arguments, separated by single spaces.
//!
//! Each side starts with `hello <version>` (this is version [`VERSION`]) and ignores lines it
//! doesn't know, so later versions can add messages; the version only changes when the meaning
//! of a message does.
//!
//! From the host ([`HostMessage`]):
//!
//! | Line | Meaning |
//! |---|---|
//! | `hello 1` | the vehicle is connected; the VUC answers with `hello`, plus `mode` once past booting (`soc_ready`) or `mode visual-off` during a silent pre-wake |
//! | `outside-temperature <degrees>` | the BSI's outside temperature in whole °C |
//! | `language <name>` | the BSI's display language |
//! | `climate <hex> on/off` | front climate frame and rear climate switch |
//! | `aids <beam> <lane> <parking> <blind-spot> <traction> <stop-start>` | driving aid states (on or off) |
//! | `aid-faults <lane> <parking> <blind-spot> <traction> <stop-start>` | driving aid fault lamps (on or off) |
//! | `driving <speed> <gear> <handbrake> <odometer> <rpm> <accel> <brake> <steering> <rl> <rr> <fuel> <instant> <range> <t1-dist> <t1-spd> <t1-conso> <t2-dist> <t2-spd> <t2-conso> <stt> <vbat>` | live driving, wheel ticks, steering, OBC, STT timer, and 12 V supply voltage |
//! | `settings <hex>` | vehicle settings fields of 0x260, without units or language |
//! | `clock <hex>` | the BSI clock broadcast (`0x276`, eight bytes) |
//! | `cluster-theme <index>` | the cluster's stored theme (1..8) |
//! | `cluster-display <mode>` | the cluster's LVDS2 mode request (`off`, `full`, `popup`, `window`) |
//! | `bsi <phase> <ignition> <shutdown-media> <economy> <radio-toggle>` | atomic BSI comfort-CAN snapshot sent on initial VUC link synchronization |
//! | `ignition <off\|on\|starter\|undefined>` | `ETAT_PRINCIP_SEV` in CAN `0x0F6` |
//! | `phase <standby\|normal\|switch-to-standby\|wakeup\|com-off>` | `PHASE_VIE` in CAN `0x036` |
//! | `shutdown-media <on\|off>` | `DMD_EXTINCTION_MEDIA` in CAN `0x036` bit 48 |
//! | `black-panel <on\|off>` | `BLACK_PANEL` display blackout in CAN `0x036` bit 27 |
//! | `economy <off\|on\|secondary>` | `ETAT_RESEAU_ELEC` in CAN `0x236` bits 0–3 |
//! | `radio-toggle <on\|off>` | `CDE_M_A_RADIO` level in CAN `0x036` bit 54 (flipped on each power/volume knob press) |
//! | `option shutdown-media-evo <on\|off>` | VUC telecoding `OPTION_SHUTDOWN_MEDIA_EVO` (default off) |
//! | `fast-shutdown` | asks the VUC for a fast shutdown without SPY (`01 11`, 12 s) |
//! | `supply low`, `supply normal` | the vehicle's supply voltage fell below the head unit's low-voltage threshold, or is back: for the board's low-voltage detector, not the VUC |
//! | `mic <on\|off>` | whether the emulated microphone forwards the PC's microphone while the guest captures (`off` feeds silence without opening the host mic) |
//! | `console <rows> <cols>` | the size of the terminal on the debug console, in characters: for the console's tty, not the VUC |
//! | `key <key> down`, `key <key> up` | a key went down or up, e.g. `key wheel-volume-up down` (names in [`Key`]) |
//! | `turn <rotary> <steps>` | a rotary encoder turned, positive clockwise: `turn volume -2` (names in [`Rotary`]) |
//!
//! From the guest ([`GuestMessage`]):
//!
//! | Line | Meaning |
//! |---|---|
//! | `hello 1` | the answer to the host's `hello` |
//! | `mode <mode>` | the application mode the VUC asks of the head unit: `user-on`, `visual-off`, `shutdown` or `software-loading` |
//! | `reached <mode>` | the head unit reports that it has reached that mode |
//! | `popup <name> <open\|close>` | a system pop-up (`01 0b`) the VUC asked the HMI to show or hide |
//! | `operational` | the head unit finished starting its full user target (normal shutdown runs without a boot-sync delay) |
//! | `mic <capturing\|idle>` | whether the guest is currently capturing from the host PC microphone |
//! | `cluster-theme <index>` | a confirmed cluster theme change |
//! | `power off` | the head unit has shut down: the vehicle cuts its power |
//! | `watchdog reset`, `watchdog logged` | a VUC watchdog expired (stopped lifesign or power-FSM ready/ack/standby timeout): the VUC resets its SoC now (the link drops), or, with `--watchdog log` ([`crate::config`]), only logged it |
//! | `can-shutdown` | the CAN plug-in stopped listening and released the buttons |
//! | `can <id> [<hex>]` | a CAN frame the firmware transmitted on `/dev/vuc_can`: 11-bit hex ID and payload bytes (standard or reassembled USDT) |
//! | `wrote <device> <hex>` | a frame the firmware wrote that the VUC doesn't handle, by the device it was written to, e.g. `wrote sys c10d04` |

use std::fmt;

use crate::can::climate::Climate;
use crate::can::{
    AidFaults, ClusterDisplayMode, ClusterTheme, DrivingAids, DrivingState, DrivingTelemetry,
    ElectricalNetwork, Gear, Ignition, Language, LifePhase, MAX_ACCEL_PEDAL, MAX_CAN_ID,
    MAX_CONSO_TENTHS, MAX_ODOMETER_TENTHS, MAX_RANGE_KM, MAX_RPM, MAX_STT_SECS,
    MAX_TRIP_DISTANCE_KM, MAX_TRIP_SPEED_KMH, TripReading, WHEEL_TICK_MODULUS,
};
use crate::keys::{Key, Rotary};
use crate::sys::{AppMode, Popup};

/// The protocol version this crate speaks.
pub const VERSION: u32 = 1;

/// Maximum CAN payload length carried in one `/dev/vuc_can` frame (the length byte is `u8`).
pub const MAX_CAN_DATA_LEN: usize = u8::MAX as usize;

/// A message from the host (the vehicle / BSI) to the VUC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostMessage {
    Hello {
        version: u32,
    },
    /// The outside sensor reading in whole °C.
    OutsideTemperature(i8),
    /// The car selected a display language.
    Language(Language),
    /// The instrument cluster requested a secondary LVDS2 display mode (`0x2d7`).
    ClusterDisplay(ClusterDisplayMode),
    /// Restore the cluster's stored theme on greeting.
    ClusterTheme(ClusterTheme),
    /// Eight-byte date and time broadcast from the BSI.
    Clock([u8; 8]),
    /// BSI vehicle settings on greeting or after a confirmed change.
    Settings(crate::can::VehicleSettings),
    /// Climate control panel state, with the rear switch.
    Climate(Climate),
    /// Driving aids confirmed by the BSI.
    Aids(DrivingAids),
    /// Per-aid fault indicator flags for the 2-bit CAN lamp fields.
    AidFaults(AidFaults),
    /// Live driving, chassis, trip-computer, and 12 V battery voltage telemetry.
    Driving(DrivingState),
    /// Atomic BSI comfort-CAN snapshot sent on initial VUC link synchronization.
    Bsi {
        life_phase: LifePhase,
        ignition: Ignition,
        shutdown_media: bool,
        electrical_network: ElectricalNetwork,
        radio_toggle: bool,
    },
    /// Main ignition state (`ETAT_PRINCIP_SEV` in CAN `0x0F6`).
    Ignition(Ignition),
    /// Comfort CAN life phase (`PHASE_VIE` in CAN `0x036`).
    LifePhase(LifePhase),
    /// BSI media shutoff request (`DMD_EXTINCTION_MEDIA` in CAN `0x036` bit 48).
    ShutdownMedia {
        active: bool,
    },
    /// Display blackout / dark-screen request (`BLACK_PANEL` in CAN `0x036` bit 27).
    BlackPanel {
        active: bool,
    },
    /// Electrical network / economy mode (`ETAT_RESEAU_ELEC` in CAN `0x236` bits 0–3).
    ElectricalNetwork(ElectricalNetwork),
    /// Facade ON/OFF button toggle level (`CDE_M_A_RADIO` in CAN `0x036` bit 54).
    RadioToggle {
        active: bool,
    },
    /// Vehicle telecoding `OPTION_SHUTDOWN_MEDIA_EVO`.
    ShutdownMediaEvo {
        enabled: bool,
    },
    /// Requests the VUC's fast shutdown without SPY (`01 11`, 12 s).
    FastShutdown,
    /// The supply voltage is below the low-voltage detector's threshold (`low`), or back above.
    Supply {
        low: bool,
    },
    /// Whether the emulated microphone forwards the host PC's microphone when the guest captures.
    Microphone {
        enabled: bool,
    },
    /// The size of the terminal on the debug console, in characters.
    ConsoleSize {
        rows: u16,
        cols: u16,
    },
    Key {
        key: Key,
        down: bool,
    },
    Turn {
        rotary: Rotary,
        steps: i32,
    },
}

/// A message from the VUC to the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuestMessage {
    Hello {
        version: u32,
    },
    /// The application mode the VUC asks of the head unit.
    Mode(AppMode),
    /// The cluster accepted the NAC's change command.
    ClusterTheme(ClusterTheme),
    /// The head unit has reached an application mode.
    Reached(AppMode),
    /// A system pop-up (`01 0b`) opened or closed by the VUC.
    Popup {
        popup: Popup,
        open: bool,
    },
    /// Startup reached the full operational target; normal shutdown runs immediately without a
    /// boot-sync delay.
    Operational,
    /// Whether the guest is currently capturing from the host PC's microphone.
    Microphone {
        capturing: bool,
    },
    /// The head unit has shut down and is to lose power.
    PowerOff,
    /// A VUC watchdog expired (lifesign or power-FSM timeout): resets the SoC (`reset`) or logs.
    Watchdog {
        reset: bool,
    },
    /// The CAN plug-in shut down on the current VUC link.
    CanShutdown,
    /// A CAN frame transmitted by the head unit on `/dev/vuc_can` (standard or reassembled USDT).
    Can {
        id: u16,
        data: Vec<u8>,
    },
    /// A frame the firmware wrote to `/dev/vuc_<device>` that the VUC doesn't handle.
    Wrote {
        device: String,
        frame: Vec<u8>,
    },
}

/// A line that names a known message but doesn't fit it.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("malformed message {line:?}")]
pub struct MalformedMessage {
    pub line: String,
}

impl fmt::Display for HostMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostMessage::Hello { version } => write!(f, "hello {version}"),
            HostMessage::OutsideTemperature(value) => write!(f, "outside-temperature {value}"),
            HostMessage::Language(language) => write!(f, "language {}", language.name()),
            HostMessage::Climate(c) => write!(f, "climate {} {}", hex(&c.front()), on_off(c.rear)),
            HostMessage::Aids(aids) => write!(
                f,
                "aids {} {} {} {} {} {}",
                on_off(aids.high_beam),
                on_off(aids.lane_keeping),
                on_off(aids.parking),
                on_off(aids.blind_spot),
                on_off(aids.traction),
                on_off(aids.stop_start)
            ),
            HostMessage::AidFaults(faults) => write!(
                f,
                "aid-faults {} {} {} {} {}",
                on_off(faults.lane_keeping),
                on_off(faults.parking),
                on_off(faults.blind_spot),
                on_off(faults.traction),
                on_off(faults.stop_start)
            ),
            HostMessage::Driving(d) => {
                let t = d.telemetry;
                write!(
                    f,
                    "driving {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {}",
                    d.speed,
                    d.gear.name(),
                    on_off(d.handbrake),
                    d.odometer,
                    t.rpm,
                    t.accel_pedal,
                    on_off(t.brake),
                    t.steering_decideg,
                    t.wheel_ticks_rl,
                    t.wheel_ticks_rr,
                    t.fuel_level_pct,
                    opt_field(t.instant_consumption_tenths),
                    t.range_km,
                    t.trip1,
                    t.trip2,
                    t.stt_secs,
                    t.battery_voltage_dv,
                )
            }
            HostMessage::Settings(settings) => write!(f, "settings {}", hex(&settings.snapshot())),
            HostMessage::Clock(bytes) => write!(f, "clock {}", hex(bytes)),
            HostMessage::ClusterTheme(theme) => write!(f, "cluster-theme {}", theme.index()),
            HostMessage::ClusterDisplay(mode) => write!(f, "cluster-display {}", mode.name()),
            HostMessage::Bsi {
                life_phase,
                ignition,
                shutdown_media,
                electrical_network,
                radio_toggle,
            } => write!(
                f,
                "bsi {life_phase} {ignition} {} {electrical_network} {}",
                on_off(*shutdown_media),
                on_off(*radio_toggle),
            ),
            HostMessage::Ignition(state) => write!(f, "ignition {state}"),
            HostMessage::LifePhase(phase) => write!(f, "phase {phase}"),
            HostMessage::ShutdownMedia { active } => {
                write!(f, "shutdown-media {}", on_off(*active))
            }
            HostMessage::BlackPanel { active } => {
                write!(f, "black-panel {}", on_off(*active))
            }
            HostMessage::ElectricalNetwork(mode) => write!(f, "economy {mode}"),
            HostMessage::RadioToggle { active } => {
                write!(f, "radio-toggle {}", on_off(*active))
            }
            HostMessage::ShutdownMediaEvo { enabled } => {
                write!(f, "option shutdown-media-evo {}", on_off(*enabled))
            }
            HostMessage::FastShutdown => f.write_str("fast-shutdown"),
            HostMessage::Supply { low: true } => f.write_str("supply low"),
            HostMessage::Supply { low: false } => f.write_str("supply normal"),
            HostMessage::Microphone { enabled } => write!(f, "mic {}", on_off(*enabled)),
            HostMessage::ConsoleSize { rows, cols } => write!(f, "console {rows} {cols}"),
            HostMessage::Key { key, down } => {
                write!(f, "key {} {}", key.name(), if *down { "down" } else { "up" })
            }
            HostMessage::Turn { rotary, steps } => write!(f, "turn {} {steps}", rotary.name()),
        }
    }
}

impl fmt::Display for GuestMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GuestMessage::Hello { version } => write!(f, "hello {version}"),
            GuestMessage::Mode(mode) => write!(f, "mode {}", mode.name()),
            GuestMessage::Reached(mode) => write!(f, "reached {}", mode.name()),
            GuestMessage::Popup { popup, open } => {
                write!(f, "popup {} {}", popup.name(), if *open { "open" } else { "close" })
            }
            GuestMessage::Operational => f.write_str("operational"),
            GuestMessage::Microphone { capturing: true } => f.write_str("mic capturing"),
            GuestMessage::Microphone { capturing: false } => f.write_str("mic idle"),
            GuestMessage::ClusterTheme(theme) => write!(f, "cluster-theme {}", theme.index()),
            GuestMessage::CanShutdown => f.write_str("can-shutdown"),
            GuestMessage::PowerOff => f.write_str("power off"),
            GuestMessage::Watchdog { reset: true } => f.write_str("watchdog reset"),
            GuestMessage::Watchdog { reset: false } => f.write_str("watchdog logged"),
            GuestMessage::Can { id, data } if data.is_empty() => write!(f, "can {id:03x}"),
            GuestMessage::Can { id, data } => write!(f, "can {id:03x} {}", hex(data)),
            GuestMessage::Wrote { device, frame } => write!(f, "wrote {device} {}", hex(frame)),
        }
    }
}

const HOST_KEYWORDS: [&str; 25] = [
    "hello",
    "outside-temperature",
    "language",
    "cluster-display",
    "cluster-theme",
    "aids",
    "aid-faults",
    "driving",
    "climate",
    "settings",
    "clock",
    "bsi",
    "ignition",
    "phase",
    "shutdown-media",
    "black-panel",
    "economy",
    "radio-toggle",
    "option",
    "fast-shutdown",
    "supply",
    "mic",
    "console",
    "key",
    "turn",
];

const GUEST_KEYWORDS: [&str; 12] = [
    "hello",
    "cluster-theme",
    "mode",
    "reached",
    "popup",
    "operational",
    "mic",
    "power",
    "watchdog",
    "can-shutdown",
    "can",
    "wrote",
];

impl HostMessage {
    /// The message on `line` (without its newline), or `None` for one this version doesn't
    /// know.
    pub fn parse(line: &str) -> Result<Option<Self>, MalformedMessage> {
        let words: Vec<&str> = line.split(' ').collect();
        let message = match words[..] {
            ["hello", version] => {
                version.parse().ok().map(|version| HostMessage::Hello { version })
            }
            ["cluster-theme", index] => {
                index.parse().ok().and_then(ClusterTheme::new).map(HostMessage::ClusterTheme)
            }
            ["outside-temperature", value] => value
                .parse()
                .ok()
                .filter(|t| crate::can::OUTSIDE_TEMPERATURE.contains(t))
                .map(HostMessage::OutsideTemperature),
            ["language", name] => Language::from_name(name).map(HostMessage::Language),
            ["aids", beam, lane, park, blind, traction, stop] => {
                parse_aids([beam, lane, park, blind, traction, stop])
            }
            ["aid-faults", lane, park, blind, traction, stop] => {
                parse_aid_faults([lane, park, blind, traction, stop])
            }
            ["driving", ref rest @ ..] => rest.try_into().ok().and_then(parse_driving),
            ["climate", data, rear] => parse_frame(data)
                .zip(parse_on_off(rear))
                .and_then(|(front, rear)| Climate::from_front(front, rear))
                .map(HostMessage::Climate),
            ["settings", data] => parse_frame(data)
                .and_then(crate::can::VehicleSettings::from_snapshot)
                .map(HostMessage::Settings),
            ["clock", data] => parse_frame(data).map(HostMessage::Clock),
            ["cluster-display", mode] => {
                ClusterDisplayMode::from_name(mode).map(HostMessage::ClusterDisplay)
            }
            ["bsi", phase, ignition, shutdown_media, economy, radio_toggle] => {
                match (
                    LifePhase::from_name(phase),
                    Ignition::from_name(ignition),
                    parse_on_off(shutdown_media),
                    ElectricalNetwork::from_name(economy),
                    parse_on_off(radio_toggle),
                ) {
                    (
                        Some(life_phase),
                        Some(ignition),
                        Some(shutdown_media),
                        Some(electrical_network),
                        Some(radio_toggle),
                    ) => Some(HostMessage::Bsi {
                        life_phase,
                        ignition,
                        shutdown_media,
                        electrical_network,
                        radio_toggle,
                    }),
                    _ => None,
                }
            }
            ["console", rows, cols] => match (rows.parse(), cols.parse()) {
                (Ok(rows @ 1..), Ok(cols @ 1..)) => Some(HostMessage::ConsoleSize { rows, cols }),
                _ => None,
            },
            ["ignition", state] => Ignition::from_name(state).map(HostMessage::Ignition),
            ["phase", phase] => LifePhase::from_name(phase).map(HostMessage::LifePhase),
            ["shutdown-media", state] => {
                parse_on_off(state).map(|active| HostMessage::ShutdownMedia { active })
            }
            ["black-panel", state] => {
                parse_on_off(state).map(|active| HostMessage::BlackPanel { active })
            }
            ["economy", mode] => {
                ElectricalNetwork::from_name(mode).map(HostMessage::ElectricalNetwork)
            }
            ["radio-toggle", state] => {
                parse_on_off(state).map(|active| HostMessage::RadioToggle { active })
            }
            ["option", "shutdown-media-evo", state] => {
                parse_on_off(state).map(|enabled| HostMessage::ShutdownMediaEvo { enabled })
            }
            ["fast-shutdown"] => Some(HostMessage::FastShutdown),
            ["supply", "low"] => Some(HostMessage::Supply { low: true }),
            ["supply", "normal"] => Some(HostMessage::Supply { low: false }),
            ["mic", state] => {
                parse_on_off(state).map(|enabled| HostMessage::Microphone { enabled })
            }
            ["key", key, direction] => Key::from_name(key).and_then(|key| match direction {
                "down" => Some(HostMessage::Key { key, down: true }),
                "up" => Some(HostMessage::Key { key, down: false }),
                _ => None,
            }),
            ["turn", rotary, steps] => Rotary::from_name(rotary)
                .zip(steps.parse().ok())
                .map(|(rotary, steps)| HostMessage::Turn { rotary, steps }),
            [keyword, ..] if HOST_KEYWORDS.contains(&keyword) => None,
            _ => return Ok(None),
        };
        message.map(Some).ok_or_else(|| MalformedMessage { line: line.to_owned() })
    }

    /// The message as a line, newline included.
    pub fn line(&self) -> String {
        format!("{self}\n")
    }
}

impl GuestMessage {
    /// The message on `line` (without its newline), or `None` for one this version doesn't
    /// know.
    pub fn parse(line: &str) -> Result<Option<Self>, MalformedMessage> {
        let words: Vec<&str> = line.split(' ').collect();
        let message = match words[..] {
            ["hello", version] => {
                version.parse().ok().map(|version| GuestMessage::Hello { version })
            }
            ["mode", mode] => AppMode::from_name(mode).map(GuestMessage::Mode),
            ["reached", mode] => AppMode::from_name(mode).map(GuestMessage::Reached),
            ["popup", popup, action] => Popup::from_name(popup).and_then(|popup| match action {
                "open" => Some(GuestMessage::Popup { popup, open: true }),
                "close" => Some(GuestMessage::Popup { popup, open: false }),
                _ => None,
            }),
            ["can-shutdown"] => Some(GuestMessage::CanShutdown),
            ["operational"] => Some(GuestMessage::Operational),
            ["mic", "capturing"] => Some(GuestMessage::Microphone { capturing: true }),
            ["mic", "idle"] => Some(GuestMessage::Microphone { capturing: false }),
            ["power", "off"] => Some(GuestMessage::PowerOff),
            ["cluster-theme", index] => {
                index.parse().ok().and_then(ClusterTheme::new).map(GuestMessage::ClusterTheme)
            }
            ["watchdog", "reset"] => Some(GuestMessage::Watchdog { reset: true }),
            ["watchdog", "logged"] => Some(GuestMessage::Watchdog { reset: false }),
            ["can", id] => parse_can_id(id).map(|id| GuestMessage::Can { id, data: Vec::new() }),
            ["can", id, data] => parse_can_id(id)
                .zip((data.len() <= MAX_CAN_DATA_LEN * 2).then(|| unhex(data)).flatten())
                .map(|(id, data)| GuestMessage::Can { id, data }),
            ["wrote", device, frame] if !device.is_empty() => {
                unhex(frame).map(|frame| GuestMessage::Wrote { device: device.to_owned(), frame })
            }
            [keyword, ..] if GUEST_KEYWORDS.contains(&keyword) => None,
            _ => return Ok(None),
        };
        message.map(Some).ok_or_else(|| MalformedMessage { line: line.to_owned() })
    }

    /// The message as a line, newline included.
    pub fn line(&self) -> String {
        format!("{self}\n")
    }
}

const fn on_off(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}

fn parse_on_off(word: &str) -> Option<bool> {
    match word {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// `bytes` as hexadecimal digits, two per byte: `c10f01`.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn parse_can_id(text: &str) -> Option<u16> {
    if text.is_empty() || text.len() > 4 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u16::from_str_radix(text, 16).ok().filter(|&id| id <= MAX_CAN_ID)
}

struct OptField<T>(Option<T>);

impl<T: fmt::Display> fmt::Display for OptField<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Some(v) => v.fmt(f),
            None => f.write_str("-"),
        }
    }
}

fn opt_field<T>(v: Option<T>) -> OptField<T> {
    OptField(v)
}

fn parse_bounded<T: std::str::FromStr + PartialOrd>(word: &str, max: T) -> Option<T> {
    word.parse::<T>().ok().filter(|v| *v <= max)
}

fn parse_opt_bounded<T: std::str::FromStr + PartialOrd>(word: &str, max: T) -> Option<Option<T>> {
    if word == "-" { Some(None) } else { parse_bounded(word, max).map(Some) }
}

fn parse_trip(w: &[&str]) -> Option<TripReading> {
    Some(TripReading {
        distance_km: parse_bounded(w[0], MAX_TRIP_DISTANCE_KM)?,
        avg_speed_kmh: parse_opt_bounded(w[1], MAX_TRIP_SPEED_KMH)?,
        avg_consumption_tenths: parse_opt_bounded(w[2], MAX_CONSO_TENTHS)?,
    })
}

fn parse_driving(w: [&str; 21]) -> Option<HostMessage> {
    Some(HostMessage::Driving(DrivingState {
        speed: w[0].parse().ok()?,
        gear: Gear::from_name(w[1])?,
        handbrake: parse_on_off(w[2])?,
        odometer: parse_bounded(w[3], MAX_ODOMETER_TENTHS)?,
        telemetry: DrivingTelemetry {
            rpm: parse_bounded(w[4], MAX_RPM)?,
            accel_pedal: parse_bounded(w[5], MAX_ACCEL_PEDAL)?,
            brake: parse_on_off(w[6])?,
            steering_decideg: w[7].parse().ok()?,
            wheel_ticks_rl: parse_bounded(w[8], WHEEL_TICK_MODULUS - 1)?,
            wheel_ticks_rr: parse_bounded(w[9], WHEEL_TICK_MODULUS - 1)?,
            fuel_level_pct: parse_bounded(w[10], 100)?,
            instant_consumption_tenths: parse_opt_bounded(w[11], MAX_CONSO_TENTHS)?,
            range_km: parse_bounded(w[12], MAX_RANGE_KM)?,
            trip1: parse_trip(&w[13..16])?,
            trip2: parse_trip(&w[16..19])?,
            stt_secs: parse_bounded(w[19], MAX_STT_SECS)?,
            battery_voltage_dv: w[20].parse().ok()?,
        },
    }))
}

fn parse_aids([beam, lane, park, blind, traction, stop]: [&str; 6]) -> Option<HostMessage> {
    Some(HostMessage::Aids(DrivingAids {
        high_beam: parse_on_off(beam)?,
        lane_keeping: parse_on_off(lane)?,
        parking: parse_on_off(park)?,
        blind_spot: parse_on_off(blind)?,
        traction: parse_on_off(traction)?,
        stop_start: parse_on_off(stop)?,
    }))
}

fn parse_aid_faults([lane, park, blind, traction, stop]: [&str; 5]) -> Option<HostMessage> {
    Some(HostMessage::AidFaults(AidFaults {
        lane_keeping: parse_on_off(lane)?,
        parking: parse_on_off(park)?,
        blind_spot: parse_on_off(blind)?,
        traction: parse_on_off(traction)?,
        stop_start: parse_on_off(stop)?,
    }))
}

fn parse_frame(data: &str) -> Option<[u8; 8]> {
    if data.len() != 16 {
        return None;
    }
    unhex(data)?.try_into().ok()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.is_empty()
        || !text.len().is_multiple_of(2)
        || !text.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mono_rejects_split_setpoints() {
        assert!(HostMessage::parse("climate 0100004c0d000000 on").is_err());
    }

    #[test]
    fn host_messages_round_trip() {
        for message in [
            HostMessage::Hello { version: VERSION },
            HostMessage::OutsideTemperature(-40),
            HostMessage::OutsideTemperature(87),
            HostMessage::Language(Language::English),
            HostMessage::Climate(Climate::default()),
            HostMessage::Aids(DrivingAids { stop_start: false, ..Default::default() }),
            HostMessage::AidFaults(AidFaults { stop_start: true, ..Default::default() }),
            HostMessage::Driving(DrivingState {
                speed: 7_550,
                gear: Gear::Drive(crate::can::ForwardGear::Fourth),
                handbrake: false,
                odometer: 100_123,
                telemetry: DrivingTelemetry {
                    rpm: 2_100,
                    accel_pedal: 80,
                    brake: false,
                    steering_decideg: -275,
                    wheel_ticks_rl: 12_345,
                    wheel_ticks_rr: 12_390,
                    fuel_level_pct: 68,
                    instant_consumption_tenths: Some(54),
                    range_km: 610,
                    trip1: TripReading {
                        distance_km: 42,
                        avg_speed_kmh: Some(62),
                        avg_consumption_tenths: Some(58),
                    },
                    trip2: TripReading::default(),
                    stt_secs: 125,
                    battery_voltage_dv: 142,
                },
            }),
            HostMessage::Driving(DrivingState {
                speed: 6_000,
                gear: Gear::Manual(crate::can::ForwardGear::Third),
                handbrake: false,
                odometer: 100_000,
                telemetry: DrivingTelemetry {
                    rpm: 2_040,
                    accel_pedal: 45,
                    brake: false,
                    steering_decideg: 0,
                    wheel_ticks_rl: 0,
                    wheel_ticks_rr: 0,
                    fuel_level_pct: 70,
                    instant_consumption_tenths: Some(50),
                    range_km: 440,
                    trip1: TripReading::default(),
                    trip2: TripReading::default(),
                    stt_secs: 0,
                    battery_voltage_dv: 142,
                },
            }),
            HostMessage::Settings(crate::can::VehicleSettings::default()),
            HostMessage::Clock([0x9a, 12, 31, 23, 59, 0, 0, 0]),
            HostMessage::ClusterDisplay(ClusterDisplayMode::NoVideo),
            HostMessage::ClusterTheme(ClusterTheme::new(4).unwrap()),
            HostMessage::ClusterDisplay(ClusterDisplayMode::FullScreen),
            HostMessage::ClusterDisplay(ClusterDisplayMode::PopUp),
            HostMessage::ClusterDisplay(ClusterDisplayMode::Window),
            HostMessage::Bsi {
                life_phase: LifePhase::Wakeup,
                ignition: Ignition::Off,
                shutdown_media: true,
                electrical_network: ElectricalNetwork::Economy,
                radio_toggle: true,
            },
            HostMessage::Ignition(Ignition::Off),
            HostMessage::Ignition(Ignition::On),
            HostMessage::Ignition(Ignition::Starter),
            HostMessage::Ignition(Ignition::Undefined),
            HostMessage::LifePhase(LifePhase::Standby),
            HostMessage::LifePhase(LifePhase::Normal),
            HostMessage::LifePhase(LifePhase::SwitchToStandby),
            HostMessage::LifePhase(LifePhase::Wakeup),
            HostMessage::LifePhase(LifePhase::ComOff),
            HostMessage::ShutdownMedia { active: true },
            HostMessage::ShutdownMedia { active: false },
            HostMessage::BlackPanel { active: true },
            HostMessage::BlackPanel { active: false },
            HostMessage::ElectricalNetwork(ElectricalNetwork::Normal),
            HostMessage::ElectricalNetwork(ElectricalNetwork::Economy),
            HostMessage::ElectricalNetwork(ElectricalNetwork::EconomySecondary),
            HostMessage::RadioToggle { active: true },
            HostMessage::RadioToggle { active: false },
            HostMessage::ShutdownMediaEvo { enabled: true },
            HostMessage::ShutdownMediaEvo { enabled: false },
            HostMessage::FastShutdown,
            HostMessage::Supply { low: true },
            HostMessage::Supply { low: false },
            HostMessage::Microphone { enabled: true },
            HostMessage::ConsoleSize { rows: 30, cols: 98 },
            HostMessage::Microphone { enabled: false },
            HostMessage::Key { key: Key::WheelVolumeUp, down: true },
            HostMessage::Key { key: Key::Menu, down: false },
            HostMessage::Turn { rotary: Rotary::Volume, steps: -3 },
        ] {
            let line = message.line();
            assert!(line.ends_with('\n'));
            assert_eq!(HostMessage::parse(line.trim_end()), Ok(Some(message)));
        }
        assert_eq!(HostMessage::Ignition(Ignition::Off).to_string(), "ignition off");
        assert_eq!(HostMessage::Supply { low: true }.to_string(), "supply low");
    }

    #[test]
    fn guest_messages_round_trip() {
        for message in [
            GuestMessage::Hello { version: 7 },
            GuestMessage::ClusterTheme(ClusterTheme::new(4).unwrap()),
            GuestMessage::Mode(AppMode::UserOn),
            GuestMessage::Reached(AppMode::VisualOff),
            GuestMessage::Popup { popup: Popup::ModeEco, open: true },
            GuestMessage::Popup { popup: Popup::PhoneOngoing, open: false },
            GuestMessage::CanShutdown,
            GuestMessage::Operational,
            GuestMessage::Microphone { capturing: true },
            GuestMessage::Microphone { capturing: false },
            GuestMessage::PowerOff,
            GuestMessage::Watchdog { reset: true },
            GuestMessage::Watchdog { reset: false },
            GuestMessage::Can { id: 0x328, data: vec![0x00, 0x01, 0x24, 0x0a, b'h', b'r', b'3'] },
            GuestMessage::Can { id: 0x0a9, data: Vec::new() },
            GuestMessage::Wrote { device: "sys".into(), frame: vec![0xc1, 0x0f, 0x01] },
        ] {
            let line = message.line();
            assert_eq!(GuestMessage::parse(line.trim_end()), Ok(Some(message)));
        }
        assert_eq!(GuestMessage::Mode(AppMode::VisualOff).to_string(), "mode visual-off");
        assert_eq!(
            GuestMessage::Popup { popup: Popup::ModeEco, open: true }.to_string(),
            "popup mode-eco open"
        );
        assert_eq!(
            GuestMessage::Can { id: 0x0a9, data: vec![0x18, 0x80] }.to_string(),
            "can 0a9 1880"
        );
        assert_eq!(GuestMessage::Can { id: 0x328, data: Vec::new() }.to_string(), "can 328");
        assert_eq!(
            GuestMessage::Wrote { device: "sys".into(), frame: vec![0xc1, 0x0f, 0x01] }.to_string(),
            "wrote sys c10f01"
        );
    }

    #[test]
    fn unknown_messages_are_ignored_and_malformed_ones_reported() {
        assert_eq!(HostMessage::parse("signal speed 50"), Ok(None));
        assert_eq!(HostMessage::parse(""), Ok(None));
        assert_eq!(GuestMessage::parse("signal speed 50"), Ok(None));
        for line in [
            "console 24",
            "console 0 80",
            "bsi",
            "bsi normal on off off",
            "bsi normal on off off maybe",
            "bsi sleeping on off off off",
            "ignition",
            "ignition maybe",
            "language",
            "language unknown",
            "outside-temperature -41",
            "outside-temperature 88",
            "outside-temperature NaN",
            "language german extra",
            "cluster-display",
            "aids on off on on off unknown",
            "driving",
            "driving 0 p on 100000 875 0 off 0 32767 0 70 - 440 0 - - 0 - - 0 142",
            "driving 0 x on 100000 875 0 off 0 0 0 70 - 440 0 - - 0 - - 0 142",
            "driving 0 d on 100000 875 0 off 0 0 0 70 - 440 0 - - 0 - - 0 142",
            "driving 0 m on 100000 875 0 off 0 0 0 70 - 440 0 - - 0 - - 0 142",
            "driving 0 d7 on 100000 875 0 off 0 0 0 70 - 440 0 - - 0 - - 0 142",
            "driving 0 d+1 on 100000 875 0 off 0 0 0 70 - 440 0 - - 0 - - 0 142",
            "driving 0 d01 on 100000 875 0 off 0 0 0 70 - 440 0 - - 0 - - 0 142",
            "driving 0 m0 on 100000 875 0 off 0 0 0 70 - 440 0 - - 0 - - 0 142",
            "driving 0 m+1 on 100000 875 0 off 0 0 0 70 - 440 0 - - 0 - - 0 142",
            "driving 0 p on 100000 875 0 off 0 0 0 101 - 440 0 - - 0 - - 0 142",
            "settings ff04000000000000",
            "clock 00",
            "clock 000000000000000z",
            "clock 000000000000000000",
            "cluster-display invalid",
            "cluster-theme 0",
            "cluster-theme 9",
            "cluster-display full extra",
            "phase",
            "phase sleeping",
            "shutdown-media",
            "shutdown-media yes",
            "black-panel",
            "black-panel maybe",
            "mic",
            "mic maybe",
            "economy",
            "economy turbo",
            "radio-toggle",
            "radio-toggle maybe",
            "option",
            "option shutdown-media-evo maybe",
            "option unknown on",
            "fast-shutdown now",
            "hello x",
            "hello 1 2",
            "supply",
            "supply 9V",
            "key louder down",
            "key menu sideways",
            "turn volume x",
            "turn dial 1",
        ] {
            assert!(HostMessage::parse(line).is_err(), "{line}");
        }
        let oversized = format!("can 328 {}", "aa".repeat(MAX_CAN_DATA_LEN + 1));
        for line in [
            "mode fast",
            "popup",
            "popup mode-eco",
            "popup unknown open",
            "popup mode-eco show",
            "power on",
            "operational now",
            "mic",
            "mic on",
            "can",
            "can 800 aa",
            "can +328 aa",
            "can 328 +a",
            "can zzz aa",
            "can 328 a",
            "can 328 zz",
            "can 328 aa bb",
            &oversized,
            "wrote sys c1f",
            "wrote sys zz",
            "reached",
        ] {
            assert!(GuestMessage::parse(line).is_err(), "{line}");
        }
    }
}
