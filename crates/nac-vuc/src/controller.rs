//! What the emulated VUC does: it turns the vehicle's state into what the firmware reads from
//! its devices, and answers what the firmware writes.
//!
//! **The lifecycle** (`vuc_sys`) follows the ignition:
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
//! **The other channels**: keys and rotary encoders become frames on the key channel
//! ([`crate::keys`]); the vehicle's CAN frames go to the sensor framework once it is ready
//! ([`crate::can`]); requests on the audio, radio, software loading and trace channels are
//! answered as the VUC does ([`crate::audio`], [`crate::swl`], [`crate::tra`]). Frames the VUC
//! takes without an answer go to the host.
//!
//! The VUC routes what the firmware writes by the channel in byte 0, not by the device it was
//! written to: the software loader reports a fault code on the diagnosis channel through
//! `/dev/vuc_swl`.
//!
//! The vehicle's supply voltage, which the link carries as well, isn't the VUC's: it is passed
//! on to the board's low-voltage detector ([`Action::Supply`]).
//!
//! [`Vuc`] is a pure state machine: events in, [`Action`]s out, and a [`deadline`](Vuc::deadline)
//! for the caller to wake it at.

use std::time::{Duration, Instant};

use crate::audio;
use crate::can::{self, Vehicle};
use crate::cuse_device::DeviceEvent;
use crate::devices::{self, VucDevice};
use crate::keys::{Keypad, rotary_frames};
use crate::protocol::{GuestMessage, HostMessage, VERSION};
use crate::sys::{self, AppMode};
use crate::{swl, tra};

/// How long the head unit may take to reach visual-off before the VUC asks for shutdown anyway
/// (the firmware gets there at once).
pub const VISUAL_OFF_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the head unit may take to shut down before the VUC cuts the power anyway: the
/// emulated unit's own shutdown takes minutes and may end unacknowledged, which isn't worth
/// waiting for (see docs/vuc.md).
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(20);

/// The devices that carry the key channel: the HMI reads one, the audio adapter the other.
const KEY_DEVICES: [VucDevice; 2] = [VucDevice::Key, VucDevice::Key2];

/// Something for the caller to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Send a frame to every reader of a device.
    Send { device: VucDevice, frame: Vec<u8> },
    /// Send a frame to one reader of a device, the open handle `handle`.
    SendTo { device: VucDevice, handle: u64, frame: Vec<u8> },
    /// Tell the host.
    Host(GuestMessage),
    /// Set the line of the board's low-voltage detector (`low`: undervoltage). The VUC link
    /// carries the vehicle's supply, but the detector is no part of the VUC: it is passed on.
    Supply { low: bool },
}

impl Action {
    fn send(device: VucDevice, frame: Vec<u8>) -> Self {
        Action::Send { device, frame }
    }
}

/// The VUC's state.
#[derive(Debug)]
pub struct Vuc {
    /// When the VUC started: its clock counts from here.
    started: Instant,

    /// The mode asked of the head unit.
    mode: AppMode,
    /// When the current step of a shutdown runs out.
    deadline: Option<Instant>,
    /// The power has been cut: nothing more happens.
    powered_off: bool,

    vehicle: Vehicle,
    /// The sensor framework's CAN plug-in has announced itself.
    can_ready: bool,
    keypad: Keypad,
}

impl Vuc {
    /// A VUC powered up at `now`, with the ignition on: it is what powers the unit.
    pub fn new(now: Instant) -> Self {
        Self {
            started: now,
            mode: AppMode::UserOn,
            deadline: None,
            powered_off: false,
            vehicle: Vehicle::default(),
            can_ready: false,
            keypad: Keypad::default(),
        }
    }

    /// The mode the VUC asks of the head unit.
    pub fn mode(&self) -> AppMode {
        self.mode
    }

    /// When [`timer`](Self::timer) wants to be called.
    pub fn deadline(&self) -> Option<Instant> {
        [self.deadline, self.keypad.deadline()].into_iter().flatten().min()
    }

    /// The firmware did something with one of the VUC's devices.
    pub fn device_event(
        &mut self,
        device: VucDevice,
        event: &DeviceEvent,
        now: Instant,
    ) -> Vec<Action> {
        match event {
            // A new reader of the lifecycle learns the mode, as the firmware reads it only at
            // its start.
            &DeviceEvent::Opened { handle } if device == VucDevice::Sys => {
                vec![Action::SendTo { device, handle, frame: self.mode.frame() }]
            }
            DeviceEvent::Wrote { frame, .. } => self.firmware_wrote(device, frame, now),
            DeviceEvent::Created | DeviceEvent::Opened { .. } | DeviceEvent::Released { .. } => {
                Vec::new()
            }
        }
    }

    /// A message from the host.
    pub fn host_message(&mut self, message: &HostMessage, now: Instant) -> Vec<Action> {
        match *message {
            HostMessage::Hello { .. } => vec![
                Action::Host(GuestMessage::Hello { version: VERSION }),
                Action::Host(GuestMessage::Mode(self.mode)),
            ],
            HostMessage::Language(language) => {
                self.vehicle.language = language;
                self.vehicle_frames()
            }
            HostMessage::ClusterDisplay(mode) => {
                self.vehicle.cluster_display = mode;
                self.vehicle_frames()
            }
            HostMessage::Ignition { on } => self.switch_ignition(on, now),
            HostMessage::Supply { low } => vec![Action::Supply { low }],
            HostMessage::Key { key, down } => to_key_devices(self.keypad.switch(key, down, now)),
            HostMessage::Turn { rotary, steps } => to_key_devices(rotary_frames(rotary, steps)),
        }
    }

    /// The host has gone: the keys it held are released. The vehicle's state stays as it was.
    pub fn host_gone(&mut self) -> Vec<Action> {
        to_key_devices(self.keypad.release_all())
    }

    /// Time has passed: acts on a [`deadline`](Self::deadline) that has run out.
    pub fn timer(&mut self, now: Instant) -> Vec<Action> {
        let mut actions = to_key_devices(self.keypad.timer(now));
        match self.deadline {
            Some(deadline) if now >= deadline => match self.mode {
                AppMode::VisualOff => actions.extend(self.ask(AppMode::Shutdown, now)),
                AppMode::Shutdown => actions.extend(self.power_off()),
                _ => self.deadline = None,
            },
            _ => {}
        }
        actions
    }

    fn switch_ignition(&mut self, on: bool, now: Instant) -> Vec<Action> {
        if on == self.vehicle.ignition || self.powered_off {
            return Vec::new();
        }
        self.vehicle.ignition = on;
        let mut actions = self.ask(if on { AppMode::UserOn } else { AppMode::VisualOff }, now);
        actions.extend(self.vehicle_frames());
        actions
    }

    fn firmware_wrote(&mut self, device: VucDevice, frame: &[u8], now: Instant) -> Vec<Action> {
        let channel = frame.first().map_or(0, |first| first & devices::CHANNEL_BITS);
        let answered = match channel {
            sys::CHANNEL => return self.lifecycle_frame(device, frame, now),
            can::CHANNEL => return self.can_frame(device, frame),
            swl::CHANNEL => swl::answer(frame).map(|answer| Action::send(VucDevice::Swl, answer)),
            tra::CHANNEL => tra::answer(frame, self.clock(now))
                .map(|answer| Action::send(VucDevice::Tra, answer)),
            audio::AUD | audio::ENGSND | audio::RAD => audio::Request::parse(frame)
                .and_then(|request| Some(Action::send(request.device(), request.answer()?))),
            _ => None,
        };
        vec![answered.unwrap_or_else(|| wrote(device, frame))]
    }

    /// The firmware wrote on the lifecycle channel.
    fn lifecycle_frame(&mut self, device: VucDevice, frame: &[u8], now: Instant) -> Vec<Action> {
        let Some(mode) = sys::reached(frame) else { return vec![wrote(device, frame)] };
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

    /// The firmware wrote on the CAN channel.
    fn can_frame(&mut self, device: VucDevice, frame: &[u8]) -> Vec<Action> {
        match can::FirmwareFrame::parse(frame) {
            Some(can::FirmwareFrame::Ready) => {
                self.can_ready = true;
                self.vehicle_frames()
            }
            Some(can::FirmwareFrame::Shutdown) => {
                self.can_ready = false;
                Vec::new()
            }
            Some(can::FirmwareFrame::Transmit { id, data }) => {
                vec![Action::Host(GuestMessage::Can { id, data })]
            }
            None => vec![wrote(device, frame)],
        }
    }

    /// The vehicle's CAN frames, if the sensor framework is listening.
    fn vehicle_frames(&self) -> Vec<Action> {
        if !self.can_ready {
            return Vec::new();
        }
        self.vehicle.frames().into_iter().map(|frame| Action::send(VucDevice::Can, frame)).collect()
    }

    /// Asks the head unit for `mode`, with the time limit of that step.
    fn ask(&mut self, mode: AppMode, now: Instant) -> Vec<Action> {
        self.mode = mode;
        self.deadline = match mode {
            AppMode::VisualOff => Some(now + VISUAL_OFF_TIMEOUT),
            AppMode::Shutdown => Some(now + SHUTDOWN_TIMEOUT),
            AppMode::UserOn | AppMode::SoftwareLoading => None,
        };
        vec![Action::send(VucDevice::Sys, mode.frame()), Action::Host(GuestMessage::Mode(mode))]
    }

    fn power_off(&mut self) -> Vec<Action> {
        self.deadline = None;
        if std::mem::replace(&mut self.powered_off, true) {
            return Vec::new();
        }
        vec![Action::Host(GuestMessage::PowerOff)]
    }

    /// The VUC's clock in milliseconds (it wraps after 49 days, as a 32-bit counter does).
    fn clock(&self, now: Instant) -> u32 {
        now.saturating_duration_since(self.started).as_millis() as u32
    }
}

/// Key channel frames, for each device that carries them.
fn to_key_devices(frames: Vec<Vec<u8>>) -> Vec<Action> {
    frames
        .into_iter()
        .flat_map(|frame| KEY_DEVICES.map(|device| Action::send(device, frame.clone())))
        .collect()
}

/// A frame the VUC takes without an answer, for the host.
fn wrote(device: VucDevice, frame: &[u8]) -> Action {
    Action::Host(GuestMessage::Wrote {
        device: device.link_name().to_owned(),
        frame: frame.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{Key, LONG_PRESS, Press, Rotary, key_frame};

    const OPENED: DeviceEvent = DeviceEvent::Opened { handle: 1 };

    fn wrote_frame(frame: &[u8]) -> DeviceEvent {
        DeviceEvent::Wrote { handle: 1, frame: frame.to_vec() }
    }

    fn reached(mode: AppMode) -> DeviceEvent {
        wrote_frame(&[0xc1, 0x03, mode.code()])
    }

    fn sys(vuc: &mut Vuc, event: &DeviceEvent, now: Instant) -> Vec<Action> {
        vuc.device_event(VucDevice::Sys, event, now)
    }

    fn greeting(mode: AppMode) -> Action {
        Action::SendTo { device: VucDevice::Sys, handle: 1, frame: mode.frame() }
    }

    fn asked(mode: AppMode) -> Vec<Action> {
        vec![Action::send(VucDevice::Sys, mode.frame()), Action::Host(GuestMessage::Mode(mode))]
    }

    const OFF: HostMessage = HostMessage::Ignition { on: false };
    const ON: HostMessage = HostMessage::Ignition { on: true };

    #[test]
    fn the_supply_is_passed_on_to_the_low_voltage_detector() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        let low = HostMessage::Supply { low: true };
        assert_eq!(vuc.host_message(&low, now), [Action::Supply { low: true }]);
        assert_eq!(vuc.mode(), AppMode::UserOn, "the VUC itself carries on");
    }

    #[test]
    fn the_unit_boots_into_user_on() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        assert_eq!(sys(&mut vuc, &OPENED, now), [greeting(AppMode::UserOn)]);
        assert_eq!(vuc.host_message(&ON, now), [], "already on");
        assert_eq!(vuc.deadline(), None);
        assert!(vuc.device_event(VucDevice::Key, &OPENED, now).is_empty(), "only sys greets");
    }

    #[test]
    fn the_host_is_greeted_with_the_mode() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        assert_eq!(
            vuc.host_message(&HostMessage::Hello { version: 1 }, now),
            [
                Action::Host(GuestMessage::Hello { version: VERSION }),
                Action::Host(GuestMessage::Mode(AppMode::UserOn)),
            ]
        );
    }

    #[test]
    fn ignition_off_leads_through_visual_off_and_shutdown_to_power_off() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        assert_eq!(vuc.host_message(&OFF, now), asked(AppMode::VisualOff));
        assert_eq!(vuc.deadline(), Some(now + VISUAL_OFF_TIMEOUT));

        let mut actions = vec![Action::Host(GuestMessage::Reached(AppMode::VisualOff))];
        actions.extend(asked(AppMode::Shutdown));
        assert_eq!(sys(&mut vuc, &reached(AppMode::VisualOff), now), actions);
        assert_eq!(vuc.deadline(), Some(now + SHUTDOWN_TIMEOUT));

        assert_eq!(
            sys(&mut vuc, &reached(AppMode::Shutdown), now),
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
        let start = Instant::now();
        let mut vuc = Vuc::new(start);
        vuc.host_message(&OFF, start);
        assert_eq!(vuc.timer(start + Duration::from_secs(1)), [], "not yet");
        let late = start + VISUAL_OFF_TIMEOUT;
        assert_eq!(vuc.timer(late), asked(AppMode::Shutdown));
        assert_eq!(vuc.timer(late + SHUTDOWN_TIMEOUT), [Action::Host(GuestMessage::PowerOff)]);
        assert_eq!(vuc.timer(late + SHUTDOWN_TIMEOUT * 2), []);
    }

    #[test]
    fn ignition_back_on_before_the_power_is_cut_resumes() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        vuc.host_message(&OFF, now);
        assert_eq!(vuc.host_message(&ON, now), asked(AppMode::UserOn));
        assert_eq!(vuc.deadline(), None);
        assert_eq!(
            sys(&mut vuc, &reached(AppMode::VisualOff), now),
            [Action::Host(GuestMessage::Reached(AppMode::VisualOff))]
        );
    }

    #[test]
    fn frames_the_vuc_doesnt_answer_go_to_the_host_by_device() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        assert_eq!(
            sys(&mut vuc, &wrote_frame(&[0xc1, 0x0f, 0x01]), now),
            [wrote(VucDevice::Sys, &[0xc1, 0x0f, 0x01])]
        );
        // The software loader's fault code, on the diagnosis channel through its own device.
        let fault = [0x50, 0x03, 0x09, 0x01];
        assert_eq!(
            vuc.device_event(VucDevice::Swl, &wrote_frame(&fault), now),
            [wrote(VucDevice::Swl, &fault)]
        );
    }

    #[test]
    fn requests_are_answered_on_their_channel() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        let answer = |vuc: &mut Vuc, device, frame: &[u8]| match &vuc.device_event(
            device,
            &wrote_frame(frame),
            now,
        )[..]
        {
            [Action::Send { device, frame }] => (*device, frame.clone()),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            answer(&mut vuc, VucDevice::EngSnd, &[0x4b, 0x01, 0x01, 0x00]).0,
            VucDevice::EngSnd
        );
        assert_eq!(answer(&mut vuc, VucDevice::Rad, &[0x62, 0x01, 0x02, 0x00]).0, VucDevice::Rad);
        assert_eq!(
            answer(&mut vuc, VucDevice::Aud, &[0x61, 0x01, 0x02, 0, 0, 0]).0,
            VucDevice::Aud
        );
        assert_eq!(answer(&mut vuc, VucDevice::Swl, &[0x49, 0x1a, 0x00]).1.len(), 11);
        let (device, sync) = answer(&mut vuc, VucDevice::Tra, &[0x47, 0x03, 0x01]);
        assert_eq!((device, &sync[..3]), (VucDevice::Tra, &[0x07, 0x03, 0x02][..]));
    }

    #[test]
    fn the_vehicle_is_sent_once_the_can_plug_in_listens() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        let can_frames = |actions: &[Action]| {
            actions
                .iter()
                .filter(|action| matches!(action, Action::Send { device: VucDevice::Can, .. }))
                .count()
        };
        let ready = [0x42, 0x00, 0x00, 0x00, 0x00, 0x01];
        let actions = vuc.device_event(VucDevice::Can, &wrote_frame(&ready), now);
        assert_eq!(can_frames(&actions), Vehicle::default().frames().len());
        assert_eq!(can_frames(&vuc.host_message(&OFF, now)), Vehicle::default().frames().len());
        vuc.device_event(VucDevice::Can, &wrote_frame(&[0x42, 0x0d]), now);
        assert_eq!(can_frames(&vuc.host_message(&ON, now)), 0, "nobody listens");

        let tx_std = [0x42, 0x01, 0x01, 0xe9, 4, 50, 0xff, 0x08, 0x00];
        assert_eq!(
            vuc.device_event(VucDevice::Can, &wrote_frame(&tx_std), now),
            [Action::Host(GuestMessage::Can { id: 0x1e9, data: vec![50, 0xff, 0x08, 0x00] })]
        );
        let tx_usdt = [0x42, 0x02, 0x03, 0x28, 1, 0x30];
        assert_eq!(
            vuc.device_event(VucDevice::Can, &wrote_frame(&tx_usdt), now),
            [Action::Host(GuestMessage::Can { id: 0x328, data: vec![0x30] })]
        );
    }

    #[test]
    fn language_changes_reach_the_can_plugin_as_soon_as_it_listens() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        let english = HostMessage::Language(can::Language::English);
        assert!(vuc.host_message(&english, now).is_empty());
        let ready = wrote_frame(&[0x42, 0, 0, 0, 0, 1]);
        let settings = |byte| {
            Action::send(VucDevice::Can, can::bus_frame(0x260, &[byte, 0, 0, 0, 0, 0, 0, 0]))
        };
        assert!(vuc.device_event(VucDevice::Can, &ready, now).contains(&settings(0x84)));
        let french = HostMessage::Language(can::Language::French);
        assert!(vuc.host_message(&french, now).contains(&settings(0x80)));
    }

    #[test]
    fn cluster_display_changes_reach_the_can_plugin_as_soon_as_it_listens() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        let full = HostMessage::ClusterDisplay(can::ClusterDisplayMode::FullScreen);
        assert!(vuc.host_message(&full, now).is_empty());
        let ready = wrote_frame(&[0x42, 0, 0, 0, 0, 1]);
        let display = |byte| {
            Action::send(VucDevice::Can, can::bus_frame(0x2d7, &[byte, 0, 0, 0, 0, 0, 0, 0]))
        };
        assert!(vuc.device_event(VucDevice::Can, &ready, now).contains(&display(0x04)));
        let off = HostMessage::ClusterDisplay(can::ClusterDisplayMode::NoVideo);
        assert!(vuc.host_message(&off, now).contains(&display(0x00)));
    }

    #[test]
    fn keys_reach_both_key_devices() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        let press = key_frame(Key::WheelMute, Press::Press);
        assert_eq!(
            vuc.host_message(&HostMessage::Key { key: Key::WheelMute, down: true }, now),
            [Action::send(VucDevice::Key, press.clone()), Action::send(VucDevice::Key2, press)]
        );
        assert_eq!(vuc.deadline(), Some(now + LONG_PRESS));
        assert_eq!(vuc.timer(now + LONG_PRESS).len(), 2, "the long press");
        let turn = HostMessage::Turn { rotary: Rotary::Volume, steps: 1 };
        assert_eq!(vuc.host_message(&turn, now).len(), 2);
    }

    #[test]
    fn keys_held_by_a_host_that_goes_are_released() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        vuc.host_message(&HostMessage::Key { key: Key::Menu, down: true }, now);
        vuc.host_message(&HostMessage::Key { key: Key::Phone, down: true }, now);
        vuc.timer(now + LONG_PRESS);
        vuc.host_message(&HostMessage::Key { key: Key::Menu, down: false }, now + LONG_PRESS);
        let release = key_frame(Key::Phone, Press::Release);
        assert_eq!(
            vuc.host_gone(),
            [Action::send(VucDevice::Key, release.clone()), Action::send(VucDevice::Key2, release)],
            "the key still held, after its long press"
        );
        assert_eq!(vuc.deadline(), None);
        assert_eq!(vuc.host_gone(), [], "nothing held any more");
        assert_eq!(vuc.mode(), AppMode::UserOn, "the ignition stays as it was");
    }
}
