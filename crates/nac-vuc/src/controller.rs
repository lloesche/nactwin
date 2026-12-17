//! What the emulated VUC does: it turns the vehicle's state into the application mode it asks
//! of the head unit, and follows the head unit through its shutdown until the power goes.
//!
//! The ignition decides:
//!
//! - **on**: the head unit runs fully ([`AppMode::UserOn`]). The vehicle powers the unit only
//!   with the ignition on, so that is also the state at boot, before the vehicle has said
//!   anything.
//! - **off**: the VUC asks for [`AppMode::VisualOff`] (screens and sound off: the firmware
//!   plays its goodbye), then, once the unit has got there, for [`AppMode::Shutdown`]. When the
//!   unit reports it has shut down, the VUC cuts the power ([`GuestMessage::PowerOff`]). The
//!   real VUC doesn't wait forever either: each step has a time limit.
//! - **on again** before the power is cut: back to [`AppMode::UserOn`].
//!
//! The vehicle's supply voltage, which the link carries as well, isn't the VUC's: it is passed
//! on to the board's low-voltage detector ([`Action::Supply`]).
//!
//! [`Vuc`] is a pure state machine: events in, [`Action`]s out, and a [`deadline`](Vuc::deadline)
//! for the caller to wake it at.

use std::time::{Duration, Instant};

use crate::device::DeviceEvent;
use crate::protocol::{GuestMessage, HostMessage, VERSION};
use crate::sys::{self, AppMode, FirmwareFrame};

/// How long the head unit may take to reach visual-off before the VUC asks for shutdown anyway
/// (the firmware gets there at once).
pub const VISUAL_OFF_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the head unit may take to shut down before the VUC cuts the power anyway: the
/// emulated unit's own shutdown takes minutes and may end unacknowledged, which isn't worth
/// waiting for (see docs/vuc.md).
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(20);

/// Something for the caller to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Send a frame to every reader of `/dev/vuc_sys`.
    Sys(Vec<u8>),
    /// Send a frame to one reader of `/dev/vuc_sys`, the open handle `handle`.
    SysTo { handle: u64, frame: Vec<u8> },
    /// Tell the host.
    Host(GuestMessage),
    /// Set the line of the board's low-voltage detector (`low`: undervoltage). The VUC link
    /// carries the vehicle's supply, but the detector is no part of the VUC: it is passed on.
    Supply { low: bool },
}

/// The VUC's state.
#[derive(Debug)]
pub struct Vuc {
    ignition: bool,
    /// The mode asked of the head unit.
    mode: AppMode,

    /// When the current step of a shutdown runs out.
    deadline: Option<Instant>,
    /// The power has been cut: nothing more happens.
    powered_off: bool,
}

impl Default for Vuc {
    /// The ignition is on: it is what powers the unit.
    fn default() -> Self {
        Self { ignition: true, mode: AppMode::UserOn, deadline: None, powered_off: false }
    }
}

impl Vuc {
    /// The mode the VUC asks of the head unit.
    pub fn mode(&self) -> AppMode {
        self.mode
    }

    /// When [`timer`](Self::timer) wants to be called.
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// The firmware did something with `/dev/vuc_sys`.
    pub fn sys_event(&mut self, event: &DeviceEvent, now: Instant) -> Vec<Action> {
        match event {
            // A new reader learns the mode, as the firmware reads it only at its start.
            &DeviceEvent::Opened { handle } => {
                vec![Action::SysTo { handle, frame: self.mode.frame().to_vec() }]
            }
            DeviceEvent::Wrote { frame, .. } => self.firmware_wrote(frame, now),
            DeviceEvent::Created | DeviceEvent::Released { .. } => Vec::new(),
        }
    }

    /// A message from the host.
    pub fn host_message(&mut self, message: &HostMessage, now: Instant) -> Vec<Action> {
        match *message {
            HostMessage::Hello { .. } => vec![
                Action::Host(GuestMessage::Hello { version: VERSION }),
                Action::Host(GuestMessage::Mode(self.mode)),
            ],
            HostMessage::Ignition { on } => self.switch_ignition(on, now),
            HostMessage::Supply { low } => vec![Action::Supply { low }],
        }
    }

    /// Time has passed: acts on a [`deadline`](Self::deadline) that has run out.
    pub fn timer(&mut self, now: Instant) -> Vec<Action> {
        match self.deadline {
            Some(deadline) if now >= deadline => match self.mode {
                AppMode::VisualOff => self.ask(AppMode::Shutdown, now),
                AppMode::Shutdown => self.power_off(),
                _ => {
                    self.deadline = None;
                    Vec::new()
                }
            },
            _ => Vec::new(),
        }
    }

    fn switch_ignition(&mut self, on: bool, now: Instant) -> Vec<Action> {
        if on == self.ignition || self.powered_off {
            return Vec::new();
        }
        self.ignition = on;
        self.ask(if on { AppMode::UserOn } else { AppMode::VisualOff }, now)
    }

    fn firmware_wrote(&mut self, frame: &[u8], now: Instant) -> Vec<Action> {
        match FirmwareFrame::parse(frame) {
            FirmwareFrame::ModeReached(mode) => {
                let mut actions = vec![Action::Host(GuestMessage::Reached(mode))];
                if mode == self.mode {
                    match mode {
                        AppMode::VisualOff => actions.extend(self.ask(AppMode::Shutdown, now)),
                        AppMode::Shutdown => actions.extend(self.power_off()),
                        _ => {}
                    }
                }
                actions
            }
            FirmwareFrame::Other(_) => vec![Action::Host(GuestMessage::Wrote {
                device: sys::LINK_NAME.to_owned(),
                frame: frame.to_vec(),
            })],
        }
    }

    /// Asks the head unit for `mode`, with the time limit of that step.
    fn ask(&mut self, mode: AppMode, now: Instant) -> Vec<Action> {
        self.mode = mode;
        self.deadline = match mode {
            AppMode::VisualOff => Some(now + VISUAL_OFF_TIMEOUT),
            AppMode::Shutdown => Some(now + SHUTDOWN_TIMEOUT),
            AppMode::UserOn | AppMode::SoftwareLoading => None,
        };
        vec![Action::Sys(mode.frame().to_vec()), Action::Host(GuestMessage::Mode(mode))]
    }

    fn power_off(&mut self) -> Vec<Action> {
        self.deadline = None;
        if std::mem::replace(&mut self.powered_off, true) {
            return Vec::new();
        }
        vec![Action::Host(GuestMessage::PowerOff)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPENED: DeviceEvent = DeviceEvent::Opened { handle: 1 };

    fn wrote(frame: &[u8]) -> DeviceEvent {
        DeviceEvent::Wrote { handle: 1, frame: frame.to_vec() }
    }

    fn reached(mode: AppMode) -> DeviceEvent {
        wrote(&[0xc1, 0x03, mode.code()])
    }

    fn greeting(mode: AppMode) -> Action {
        Action::SysTo { handle: 1, frame: mode.frame().to_vec() }
    }

    fn sys(mode: AppMode) -> Action {
        Action::Sys(mode.frame().to_vec())
    }

    fn asked(mode: AppMode) -> Vec<Action> {
        vec![sys(mode), Action::Host(GuestMessage::Mode(mode))]
    }

    const OFF: HostMessage = HostMessage::Ignition { on: false };
    const ON: HostMessage = HostMessage::Ignition { on: true };

    #[test]
    fn the_supply_is_passed_on_to_the_low_voltage_detector() {
        let mut vuc = Vuc::default();
        let low = HostMessage::Supply { low: true };
        assert_eq!(vuc.host_message(&low, Instant::now()), [Action::Supply { low: true }]);
        assert_eq!(vuc.mode(), AppMode::UserOn, "the VUC itself carries on");
    }

    #[test]
    fn the_unit_boots_into_user_on() {
        let mut vuc = Vuc::default();
        let now = Instant::now();
        assert_eq!(vuc.sys_event(&OPENED, now), [greeting(AppMode::UserOn)]);
        assert_eq!(vuc.host_message(&ON, now), [], "already on");
        assert_eq!(vuc.deadline(), None);
    }

    #[test]
    fn the_host_is_greeted_with_the_mode() {
        let mut vuc = Vuc::default();
        assert_eq!(
            vuc.host_message(&HostMessage::Hello { version: 1 }, Instant::now()),
            [
                Action::Host(GuestMessage::Hello { version: VERSION }),
                Action::Host(GuestMessage::Mode(AppMode::UserOn)),
            ]
        );
    }

    #[test]
    fn ignition_off_leads_through_visual_off_and_shutdown_to_power_off() {
        let mut vuc = Vuc::default();
        let now = Instant::now();
        assert_eq!(vuc.host_message(&OFF, now), asked(AppMode::VisualOff));
        assert_eq!(vuc.deadline(), Some(now + VISUAL_OFF_TIMEOUT));

        let mut actions = vec![Action::Host(GuestMessage::Reached(AppMode::VisualOff))];
        actions.extend(asked(AppMode::Shutdown));
        assert_eq!(vuc.sys_event(&reached(AppMode::VisualOff), now), actions);
        assert_eq!(vuc.deadline(), Some(now + SHUTDOWN_TIMEOUT));

        assert_eq!(
            vuc.sys_event(&reached(AppMode::Shutdown), now),
            [
                Action::Host(GuestMessage::Reached(AppMode::Shutdown)),
                Action::Host(GuestMessage::PowerOff),
            ]
        );
        assert_eq!(vuc.deadline(), None);
        assert_eq!(vuc.host_message(&ON, now), [], "the power is gone");
    }

    #[test]
    fn a_unit_that_doesnt_answer_is_shut_down_by_the_clock() {
        let mut vuc = Vuc::default();
        let start = Instant::now();
        vuc.host_message(&OFF, start);
        assert_eq!(vuc.timer(start + Duration::from_secs(1)), [], "not yet");
        let late = start + VISUAL_OFF_TIMEOUT;
        assert_eq!(vuc.timer(late), asked(AppMode::Shutdown));
        assert_eq!(vuc.timer(late + SHUTDOWN_TIMEOUT), [Action::Host(GuestMessage::PowerOff)]);
        assert_eq!(vuc.timer(late + SHUTDOWN_TIMEOUT * 2), []);
    }

    #[test]
    fn ignition_back_on_before_the_power_is_cut_resumes() {
        let mut vuc = Vuc::default();
        let now = Instant::now();
        vuc.host_message(&OFF, now);
        assert_eq!(vuc.host_message(&ON, now), asked(AppMode::UserOn));
        assert_eq!(vuc.deadline(), None);
        assert_eq!(
            vuc.sys_event(&reached(AppMode::VisualOff), now),
            [Action::Host(GuestMessage::Reached(AppMode::VisualOff))]
        );
    }

    #[test]
    fn other_frames_are_passed_to_the_host() {
        let mut vuc = Vuc::default();
        assert_eq!(
            vuc.sys_event(&wrote(&[0xc1, 0x0f, 0x01]), Instant::now()),
            [Action::Host(GuestMessage::Wrote {
                device: sys::LINK_NAME.into(),
                frame: vec![0xc1, 0x0f, 0x01]
            })]
        );
    }
}
