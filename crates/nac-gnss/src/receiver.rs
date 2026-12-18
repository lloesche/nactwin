//! The GNSS receiver: a SiRFstarV module as the head unit's board wires it.
//!
//! The board supplies the module while the unit is on (the unit's power handling, `libgph`,
//! switches its supply only on another project's board). The SoC holds it in reset, selects
//! its boot mode and pulses its ON_OFF line; the module answers on its WAKEUP line and, while
//! at full power, talks SiRF binary on the UART at 115200 baud: a navigation epoch every second, after its time pulse,
//! and answers to the SoC's commands. The firmware's power handling (`libgph`) drives the
//! lines, its GNSS library (`libgnssAccessLib`) the UART.
//!
//! [`Receiver`] is the module's behaviour; the I/O is the guest daemon's (`nac-gnssd`).

use std::fmt;
use std::str::FromStr;
use std::time::SystemTime;

use crate::fix::{Fix, GpsTime, UtcTime};
use crate::message::{self, mid};
use crate::osp;
use crate::sky::sky;

/// The SoC's lines into the module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// A rising edge toggles the module between hibernation and full power.
    OnOff,
    /// High holds the module in reset (the SoC's line is inverted onto the module's nRESET).
    Reset,
    /// High at reset: the module starts its boot loader instead of navigating.
    Boot,
}

/// The levels the SoC drives on its lines into the module.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Inputs {
    on_off: bool,
    reset: bool,
    boot: bool,
}

impl Inputs {
    fn level(&mut self, input: Input) -> &mut bool {
        match input {
            Input::OnOff => &mut self.on_off,
            Input::Reset => &mut self.reset,
            Input::Boot => &mut self.boot,
        }
    }
}

/// The module's lines to the SoC.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Outputs {
    /// High while at full power.
    pub wakeup: bool,
}

/// What the module is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Power {
    /// Held in reset.
    Reset,
    /// Running its boot loader, waiting to be programmed.
    BootLoader,
    /// Supplied and asleep: an ON_OFF pulse wakes it.
    Hibernating,
    /// Navigating: an ON_OFF pulse sends it to hibernation.
    Running,
}

impl Power {
    const ALL: [Power; 4] = [Power::Reset, Power::BootLoader, Power::Hibernating, Power::Running];
}

/// The name [`Power`]'s `Display` gives.
impl FromStr for Power {
    type Err = ();

    fn from_str(name: &str) -> Result<Self, ()> {
        Power::ALL.into_iter().find(|power| power.to_string() == name).ok_or(())
    }
}

impl fmt::Display for Power {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Power::Reset => "reset",
            Power::BootLoader => "boot-loader",
            Power::Hibernating => "hibernating",
            Power::Running => "running",
        })
    }
}

/// The navigation systems the module tracks (the emulated sky's).
const SYSTEMS: u16 = message::TECHNOLOGY_GPS | message::TECHNOLOGY_GLONASS;

/// The receiver module.
#[derive(Debug)]
pub struct Receiver {
    power: Power,
    inputs: Inputs,
}

impl Default for Receiver {
    /// A module just powered up, the SoC's lines low: hibernating. The SoC's levels follow
    /// ([`Receiver::set_input`]).
    fn default() -> Self {
        Self { power: Power::Hibernating, inputs: Inputs::default() }
    }
}

impl Receiver {
    pub fn power(&self) -> Power {
        self.power
    }

    pub fn outputs(&self) -> Outputs {
        Outputs { wakeup: self.power == Power::Running }
    }

    /// The SoC drives `level` on `input` now.
    pub fn set_input(&mut self, input: Input, level: bool) {
        let was = std::mem::replace(self.inputs.level(input), level);
        let rising = level && !was;
        match input {
            Input::Reset if level => self.power = Power::Reset,
            // Coming out of reset, it starts.
            Input::Reset if self.power == Power::Reset => self.restart(),
            Input::OnOff if rising => {
                self.power = match self.power {
                    Power::Hibernating => Power::Running,
                    Power::Running => Power::Hibernating,
                    other => other,
                };
            }
            _ => {}
        }
    }

    /// Starts afresh: hibernating, or in its boot loader with the boot line high.
    fn restart(&mut self) {
        self.power = if self.inputs.boot { Power::BootLoader } else { Power::Hibernating };
    }

    /// The module's answer to a command from the SoC (an OSP payload), as bytes on the UART.
    /// Only a running module listens.
    pub fn command(&self, payload: &[u8]) -> Vec<u8> {
        if self.power != Power::Running || payload.is_empty() {
            return Vec::new();
        }
        let replies = match payload[0] {
            mid::POLL_SOFTWARE_VERSION => vec![message::software_version()],
            mid::GNSS_CONFIGURATION => match payload.get(1) {
                Some(&message::SID_LOCATION_TECHNOLOGY) => {
                    vec![message::ack(payload), message::location_technology(SYSTEMS)]
                }
                _ => vec![message::ack(payload)],
            },
            // Everything else the firmware sends (the extended ephemeris' settings, MID 232,
            // among them) the module takes and acknowledges. It keeps its output as it is:
            // the firmware leaves the message rates alone (it sets them only for its debug
            // messages, of which it asks for none).
            _ => vec![message::ack(payload)],
        };
        replies.iter().flat_map(|reply| osp::frame(reply)).collect()
    }

    /// Whether the module pulses its time pulse now: while running.
    pub fn time_pulse(&self) -> bool {
        self.power == Power::Running
    }

    /// The navigation epoch for the second starting at `time`, as bytes on the UART: the
    /// solution (at `fix`, or none) and the satellites. Nothing unless running.
    pub fn epoch(&self, time: SystemTime, fix: Option<&Fix>) -> Vec<u8> {
        if self.power != Power::Running {
            return Vec::new();
        }
        let gps = GpsTime::from_utc(time);
        let utc = UtcTime::from_system(time);
        let sky = match fix {
            Some(_) => sky(u32::from(utc.hour) * 3600 + u32::from(utc.minute) * 60),
            None => Vec::new(),
        };
        let mut bytes = osp::frame(&message::nav_data(gps, utc, fix, &sky));
        for page in message::satellite_data(gps, &sky) {
            bytes.extend(osp::frame(&page));
        }
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osp::Deframer;
    use std::time::{Duration, UNIX_EPOCH};

    /// Reset and woken by raising ON_OFF, as the firmware's power handling does it.
    fn running() -> Receiver {
        let mut receiver = Receiver::default();
        receiver.set_input(Input::Reset, true);
        receiver.set_input(Input::Reset, false);
        receiver.set_input(Input::OnOff, true);
        assert_eq!(receiver.power(), Power::Running);
        receiver
    }

    /// A pulse on ON_OFF.
    fn pulse(receiver: &mut Receiver) {
        receiver.set_input(Input::OnOff, true);
        receiver.set_input(Input::OnOff, false);
    }

    fn payloads(bytes: &[u8]) -> Vec<Vec<u8>> {
        Deframer::default().push(bytes)
    }

    fn noon() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_797_544_800 - 10 * 3600)
    }

    #[test]
    fn reset_and_on_off_pulses_drive_the_power_state() {
        let mut receiver = Receiver::default();
        assert_eq!(receiver.power(), Power::Hibernating);
        assert_eq!(receiver.outputs(), Outputs { wakeup: false });
        pulse(&mut receiver);
        assert_eq!(receiver.power(), Power::Running);
        assert_eq!(receiver.outputs(), Outputs { wakeup: true });
        pulse(&mut receiver);
        assert_eq!(receiver.power(), Power::Hibernating);
        // Only a rising edge counts: a high level held, or lowered, changes nothing.
        receiver.set_input(Input::OnOff, true);
        receiver.set_input(Input::OnOff, true);
        receiver.set_input(Input::OnOff, false);
        assert_eq!(receiver.power(), Power::Running);

        receiver.set_input(Input::Reset, true);
        assert_eq!(receiver.power(), Power::Reset);
        pulse(&mut receiver);
        assert_eq!(receiver.power(), Power::Reset);
        receiver.set_input(Input::Reset, false);
        assert_eq!(receiver.power(), Power::Hibernating);
    }

    #[test]
    fn the_boot_line_at_reset_starts_the_boot_loader() {
        let mut receiver = Receiver::default();
        receiver.set_input(Input::Reset, true);
        receiver.set_input(Input::Boot, true);
        receiver.set_input(Input::Reset, false);
        assert_eq!(receiver.power(), Power::BootLoader);
        pulse(&mut receiver);
        assert_eq!(receiver.power(), Power::BootLoader);
        assert!(receiver.epoch(noon(), Some(&Fix::PARKED)).is_empty());
    }

    #[test]
    fn a_running_receiver_reports_an_epoch_every_second() {
        let receiver = running();
        let epoch = payloads(&receiver.epoch(noon(), Some(&Fix::PARKED)));
        assert_eq!(epoch.len(), 2);
        assert_eq!(&epoch[0][..2], &[67, 1]);
        assert_eq!(&epoch[0][2..6], &[0, 0, 0, 0]);
        assert_eq!(&epoch[1][..2], &[67, 16]);
        assert!(epoch[1][17] > 0);

        let lost = payloads(&receiver.epoch(noon(), None));
        assert_ne!(&lost[0][2..6], &[0, 0, 0, 0]);
        assert_eq!(lost[1][17], 0);

        let asleep = Receiver::default();
        assert!(asleep.epoch(noon(), Some(&Fix::PARKED)).is_empty());
        assert!(!asleep.time_pulse());
        assert!(running().time_pulse());
    }

    #[test]
    fn commands_are_answered() {
        let receiver = running();
        assert_eq!(payloads(&receiver.command(&[132, 0])), [message::software_version()]);
        assert_eq!(payloads(&receiver.command(&[166, 0, 67, 2, 0, 0, 0, 0])), [vec![11, 166]]);
        assert_eq!(payloads(&receiver.command(&[232, 0x53, 0, 1, 1, 0])), [vec![11, 232, 0x53]]);
        assert_eq!(payloads(&receiver.command(&[222, 16, 0, 3])), [vec![11, 222, 16]]);
        assert_eq!(
            payloads(&receiver.command(&[222, 17])),
            [vec![11, 222, 17], message::location_technology(3)]
        );

        assert!(Receiver::default().command(&[132, 0]).is_empty());
    }
}
