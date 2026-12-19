//! What the emulated VUC does: it turns the vehicle's CAN signals and keys into what the firmware
//! reads from its devices, runs the power state machine ([`crate::power`]), and answers what
//! the firmware writes.
//!
//! **The lifecycle** (`vuc_sys`) is decided by [`PowerMachine`] solely from the BSI's comfort-CAN
//! signals (`PHASE_VIE`, `ETAT_PRINCIP_SEV`, `DMD_EXTINCTION_MEDIA`, `CDE_M_A_RADIO`,
//! `ETAT_RESEAU_ELEC`) and the SoC's `vuc_sys` reports (`c1 00` ready, `c1 03` mode reached,
//! `c1 0f` HMI ready, `c1 12` fast shutdown acknowledgement).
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

use std::time::{Instant, SystemTime};

use crate::audio;
use crate::can::{self, DateTime, Vehicle};
use crate::cuse_device::DeviceEvent;
use crate::devices::{self, VucDevice};
use crate::keys::{Keypad, rotary_frames};
use crate::lifesign::SocState;
use crate::power::{PowerEvent, PowerMachine, PowerOutput};
use crate::protocol::{GuestMessage, HostMessage, VERSION};
use crate::sys::{self, AppMode};
use crate::{swl, tra};

/// The devices that carry the key channel: the HMI reads one, the audio adapter the other.
const KEY_DEVICES: [VucDevice; 2] = [VucDevice::Key, VucDevice::Key2];

/// Something for the caller to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Send a frame to every reader of a device.
    Send { device: VucDevice, frame: Vec<u8> },
    /// Send a periodic frame to every reader of a device without logging every tick.
    SendPeriodic { device: VucDevice, frame: Vec<u8> },
    /// Send a frame to one reader of a device, the open handle `handle`.
    SendTo { device: VucDevice, handle: u64, frame: Vec<u8> },
    /// Tell the host.
    Host(GuestMessage),
    /// Set the line of the board's low-voltage detector (`low`: undervoltage). The VUC link
    /// carries the vehicle's supply, but the detector is no part of the VUC: it is passed on.
    Supply { low: bool },
    /// Reset the SoC because a VUC power/lifecycle watchdog expired (becomes a log entry under
    /// `--watchdog log`).
    Reset { reason: &'static str },
}

impl Action {
    fn send(device: VucDevice, frame: Vec<u8>) -> Self {
        Action::Send { device, frame }
    }
}

/// Schedule state of the periodic CAN `0x276` car-clock broadcast.
#[derive(Clone, Copy, Debug)]
enum ClockState {
    /// Not broadcasting (CAN plug-in hasn't announced itself, shut down, or powered off).
    Stopped,
    /// Armed at `at`: the first valid broadcast is emitted via [`Action::Send`] (logged once),
    /// then transitions to [`Self::Running`].
    Armed(Instant),
    /// Broadcasting every [`can::CLOCK_PERIOD`] via [`Action::SendPeriodic`].
    Running(Instant),
}

/// Periodic CAN `0x276` car-clock broadcast state.
#[derive(Debug)]
struct CarClock {
    /// Signed offset in seconds from UTC to the car's local wall-clock time.
    utc_offset_secs: i32,
    state: ClockState,
}

impl CarClock {
    fn new(utc_offset_secs: i32) -> Self {
        Self { utc_offset_secs, state: ClockState::Stopped }
    }

    fn arm(&mut self, at: Instant) {
        self.state = ClockState::Armed(at);
    }

    fn stop(&mut self) {
        self.state = ClockState::Stopped;
    }

    fn deadline(&self) -> Option<Instant> {
        match self.state {
            ClockState::Stopped => None,
            ClockState::Armed(due) | ClockState::Running(due) => Some(due),
        }
    }

    /// Emits `0x276` if due at `now` and schedules the next tick without bursting after pauses.
    fn tick(&mut self, now: Instant, utc: SystemTime) -> Option<Action> {
        let next = now + can::CLOCK_PERIOD;
        match self.state {
            ClockState::Armed(due) if now >= due => {
                self.state = ClockState::Armed(next);
                let frame = DateTime::from_utc(utc, self.utc_offset_secs, true)
                    .and_then(can::clock_frame)?;
                self.state = ClockState::Running(next);
                Some(Action::send(VucDevice::Can, frame))
            }
            ClockState::Running(due) if now >= due => {
                self.state = ClockState::Running(next);
                let frame = DateTime::from_utc(utc, self.utc_offset_secs, true)
                    .and_then(can::clock_frame)?;
                Some(Action::SendPeriodic { device: VucDevice::Can, frame })
            }
            _ => None,
        }
    }
}

/// The VUC's state.
#[derive(Debug)]
pub struct Vuc {
    /// When the VUC started: its clock counts from here.
    started: Instant,
    power: PowerMachine,
    /// Last BSI CAN state received from the host (mirrored directly to `/dev/vuc_can`).
    vehicle: Vehicle,
    /// The sensor framework's CAN plug-in has announced itself.
    can_ready: bool,
    /// Periodic car date/time broadcast on CAN `0x276`.
    car_clock: CarClock,
    keypad: Keypad,
}

impl Vuc {
    /// A VUC powered up at `now` (`OPTION_SHUTDOWN_MEDIA_EVO` off, parked with ignition on).
    pub fn new(now: Instant) -> Self {
        Self {
            started: now,
            power: PowerMachine::new(false),
            vehicle: Vehicle::default(),
            can_ready: false,
            car_clock: CarClock::new(0),
            keypad: Keypad::default(),
        }
    }

    /// Sets the signed UTC offset in seconds (within `±crate::config::MAX_UTC_OFFSET_SECS`) used
    /// to derive the car's local clock on CAN `0x276`.
    pub fn with_utc_offset(mut self, utc_offset_secs: i32) -> Self {
        self.car_clock.utc_offset_secs = utc_offset_secs;
        self
    }

    /// The application mode the VUC currently asks of (or targets for) the head unit.
    pub fn mode(&self) -> AppMode {
        self.power.mode()
    }

    /// Returns `true` when the VUC has asked the SoC to shut down or already cut power.
    pub fn is_shutting_down(&self) -> bool {
        self.power.is_shutting_down()
    }

    /// Last BSI CAN vehicle state received from the host.
    pub fn vehicle(&self) -> &Vehicle {
        &self.vehicle
    }

    /// The SoC's GPIO state lines changed (e.g. `OS_BASE_RUNNING` starts `SOC_READY_TIMEOUT`).
    pub fn soc_state(&mut self, state: SocState, now: Instant) -> Vec<Action> {
        match state {
            SocState::BaseRunning => self.power_event(PowerEvent::SocBaseRunning, now),
            SocState::KernelStarted => Vec::new(),
        }
    }

    /// When [`timer`](Self::timer) wants to be called.
    pub fn deadline(&self) -> Option<Instant> {
        [self.power.deadline(), self.keypad.deadline(), self.car_clock.deadline()]
            .into_iter()
            .flatten()
            .min()
    }

    /// The firmware did something with one of the VUC's devices.
    pub fn device_event(
        &mut self,
        device: VucDevice,
        event: &DeviceEvent,
        now: Instant,
    ) -> Vec<Action> {
        match event {
            // Once past `Booting`, a new reader of `/dev/vuc_sys` learns the active mode at once.
            // During `Booting`, the VUC waits for `c1 00` (which NodeStateManager writes right
            // after opening `/dev/vuc_sys`) before sending the first mode frame.
            &DeviceEvent::Opened { handle } if device == VucDevice::Sys => self
                .power
                .active_mode_frame()
                .map(|frame| Action::SendTo { device, handle, frame })
                .into_iter()
                .collect(),
            DeviceEvent::Wrote { frame, .. } => self.firmware_wrote(device, frame, now),
            DeviceEvent::Created | DeviceEvent::Opened { .. } | DeviceEvent::Released { .. } => {
                Vec::new()
            }
        }
    }

    /// A message from the host (the vehicle / BSI).
    pub fn host_message(&mut self, message: &HostMessage, now: Instant) -> Vec<Action> {
        match *message {
            HostMessage::Hello { .. } => {
                let mut actions = vec![
                    Action::Host(GuestMessage::Hello { version: VERSION }),
                    Action::Host(GuestMessage::Mode(self.power.mode())),
                ];
                if let Some(popup) = self.power.active_popup() {
                    actions.push(Action::Host(GuestMessage::Popup { popup, open: true }));
                }
                if self.power.is_powered_off() {
                    actions.push(Action::Host(GuestMessage::PowerOff));
                }
                actions
            }
            HostMessage::Language(language) => {
                self.vehicle.language = language;
                self.vehicle_frames()
            }
            HostMessage::ClusterDisplay(mode) => {
                self.vehicle.cluster_display = mode;
                self.vehicle_frames()
            }
            HostMessage::Bsi {
                life_phase,
                ignition,
                shutdown_media,
                electrical_network,
                radio_toggle,
            } => self.update_vehicle(now, |v| {
                v.life_phase = life_phase;
                v.ignition = ignition;
                v.shutdown_media = shutdown_media;
                v.electrical_network = electrical_network;
                v.radio_toggle = radio_toggle;
            }),
            HostMessage::Ignition(ignition) => self.update_vehicle(now, |v| v.ignition = ignition),
            HostMessage::LifePhase(phase) => self.update_vehicle(now, |v| v.life_phase = phase),
            HostMessage::ShutdownMedia { active } => {
                self.update_vehicle(now, |v| v.shutdown_media = active)
            }
            HostMessage::ElectricalNetwork(net) => {
                self.update_vehicle(now, |v| v.electrical_network = net)
            }
            HostMessage::RadioToggle { active } => {
                self.update_vehicle(now, |v| v.radio_toggle = active)
            }
            HostMessage::ShutdownMediaEvo { enabled } => {
                self.power_event(PowerEvent::ShutdownMediaEvo(enabled), now)
            }
            HostMessage::FastShutdown => self.power_event(PowerEvent::RequestFastShutdown, now),
            HostMessage::Supply { low } => vec![Action::Supply { low }],
            HostMessage::Key { key, down } => to_key_devices(self.keypad.switch(key, down, now)),
            HostMessage::Turn { rotary, steps } => to_key_devices(rotary_frames(rotary, steps)),
        }
    }

    /// The host has gone: the keys it held are released. The vehicle's state stays as it was.
    pub fn host_gone(&mut self) -> Vec<Action> {
        to_key_devices(self.keypad.release_all())
    }

    /// Time has passed: acts on any [`deadline`](Self::deadline) that has run out, using `utc`
    /// for periodic car-clock (`0x276`) broadcasts.
    pub fn timer(&mut self, now: Instant, utc: SystemTime) -> Vec<Action> {
        let mut actions = to_key_devices(self.keypad.timer(now));
        let power = self.power.timer(now);
        actions.extend(self.apply_power(power));
        actions.extend(self.car_clock.tick(now, utc));
        actions
    }

    fn update_vehicle(&mut self, now: Instant, update: impl FnOnce(&mut Vehicle)) -> Vec<Action> {
        if self.power.is_powered_off() {
            return Vec::new();
        }
        let prev = self.vehicle;
        update(&mut self.vehicle);
        if self.vehicle == prev {
            return Vec::new();
        }
        let mut actions = self.power_event(PowerEvent::VehicleChanged { prev: &prev }, now);
        actions.extend(self.vehicle_frames());
        actions
    }

    fn firmware_wrote(&mut self, device: VucDevice, frame: &[u8], now: Instant) -> Vec<Action> {
        let channel = frame.first().map_or(0, |first| first & devices::CHANNEL_BITS);
        let answered = match channel {
            sys::CHANNEL => return self.lifecycle_frame(device, frame, now),
            can::CHANNEL => return self.can_frame(device, frame, now),
            swl::CHANNEL => swl::answer(frame).map(|answer| Action::send(VucDevice::Swl, answer)),
            tra::CHANNEL => tra::answer(frame, self.clock(now))
                .map(|answer| Action::send(VucDevice::Tra, answer)),
            audio::AUD | audio::ENGSND | audio::RAD => audio::Request::parse(frame)
                .and_then(|request| Some(Action::send(request.device(), request.answer()?))),
            _ => None,
        };
        vec![answered.unwrap_or_else(|| wrote(device, frame))]
    }

    /// The firmware wrote on the lifecycle channel (`/dev/vuc_sys`).
    fn lifecycle_frame(&mut self, device: VucDevice, frame: &[u8], now: Instant) -> Vec<Action> {
        match sys::FirmwareFrame::parse(frame) {
            Some(sys::FirmwareFrame::Ready) => self.power_event(PowerEvent::SocReady, now),
            Some(sys::FirmwareFrame::Reached(mode)) => {
                let mut actions = vec![Action::Host(GuestMessage::Reached(mode))];
                actions.extend(self.power_event(PowerEvent::ModeReached(mode), now));
                actions
            }
            Some(sys::FirmwareFrame::HmiReady) => self.power_event(PowerEvent::HmiReady, now),
            Some(sys::FirmwareFrame::FastShutdownAck) => {
                self.power_event(PowerEvent::FastShutdownAck, now)
            }
            Some(
                sys::FirmwareFrame::PhoneActive(_)
                | sys::FirmwareFrame::SwlCriticalSection(_)
                | sys::FirmwareFrame::EmergencyShutdownAck
                | sys::FirmwareFrame::Temperature(_),
            )
            | None => vec![wrote(device, frame)],
        }
    }

    /// The firmware wrote on the CAN channel.
    fn can_frame(&mut self, device: VucDevice, frame: &[u8], now: Instant) -> Vec<Action> {
        match can::FirmwareFrame::parse(frame) {
            Some(can::FirmwareFrame::Ready) => {
                self.can_ready = true;
                if !self.power.is_powered_off() {
                    self.car_clock.arm(now);
                }
                self.vehicle_frames()
            }
            Some(can::FirmwareFrame::Shutdown) => {
                self.can_ready = false;
                self.car_clock.stop();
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

    fn power_event(&mut self, event: PowerEvent<'_>, now: Instant) -> Vec<Action> {
        let outputs = self.power.handle(&self.vehicle, event, now);
        self.apply_power(outputs)
    }

    fn apply_power(&mut self, outputs: Vec<PowerOutput>) -> Vec<Action> {
        let mut actions = Vec::new();
        for output in outputs {
            match output {
                PowerOutput::AskMode(mode) => {
                    actions.push(Action::send(VucDevice::Sys, mode.frame()));
                    actions.push(Action::Host(GuestMessage::Mode(mode)));
                }
                PowerOutput::FastShutdown => {
                    actions.push(Action::send(VucDevice::Sys, sys::fast_shutdown_frame()));
                    actions.push(Action::Host(GuestMessage::Mode(AppMode::Shutdown)));
                }
                PowerOutput::Popup { popup, open } => {
                    actions.push(Action::send(VucDevice::Sys, popup.frame(open)));
                    actions.push(Action::Host(GuestMessage::Popup { popup, open }));
                }
                PowerOutput::PowerOff => {
                    self.car_clock.stop();
                    actions.push(Action::Host(GuestMessage::PowerOff));
                }
                PowerOutput::Reset { reason } => {
                    actions.push(Action::Reset { reason });
                }
            }
        }
        actions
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
    use std::time::Duration;

    use super::*;
    use crate::can::{ElectricalNetwork, Ignition, LifePhase};
    use crate::keys::{Key, LONG_PRESS, Press, Rotary, key_frame};
    use crate::power::{
        FAST_SHUTDOWN_TIMEOUT, LVDS_DOWN_TIMEOUT, NORMAL_SHUTDOWN_TIMEOUT, POPUP_DURATION,
        SOC_READY_TIMEOUT,
    };
    use crate::sys::Popup;

    const OPENED: DeviceEvent = DeviceEvent::Opened { handle: 1 };

    fn wrote_frame(frame: &[u8]) -> DeviceEvent {
        DeviceEvent::Wrote { handle: 1, frame: frame.to_vec() }
    }

    fn soc_ready() -> DeviceEvent {
        wrote_frame(&[0xc1, 0x00, 0x00, 0x00, 0x00, 0x00])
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

    const OFF: HostMessage = HostMessage::Ignition(Ignition::Off);
    const ON: HostMessage = HostMessage::Ignition(Ignition::On);

    fn booted(now: Instant) -> Vuc {
        let mut vuc = Vuc::new(now);
        assert_eq!(sys(&mut vuc, &OPENED, now), [], "waits for c1 00 before asking first mode");
        assert_eq!(sys(&mut vuc, &soc_ready(), now), asked(AppMode::UserOn));
        assert_eq!(
            sys(&mut vuc, &reached(AppMode::UserOn), now),
            [Action::Host(GuestMessage::Reached(AppMode::UserOn))]
        );
        vuc
    }

    #[test]
    fn the_supply_is_passed_on_to_the_low_voltage_detector() {
        let now = Instant::now();
        let mut vuc = booted(now);
        let low = HostMessage::Supply { low: true };
        assert_eq!(vuc.host_message(&low, now), [Action::Supply { low: true }]);
        assert_eq!(vuc.mode(), AppMode::UserOn, "the VUC itself carries on");
    }

    #[test]
    fn the_unit_boots_into_user_on_and_greets_later_sys_readers() {
        let now = Instant::now();
        let mut vuc = booted(now);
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
    fn ignition_off_enters_visual_off_and_bsi_standby_runs_normal_shutdown() {
        let now = Instant::now();
        let mut vuc = booted(now);

        assert_eq!(vuc.host_message(&OFF, now), asked(AppMode::VisualOff));
        assert_eq!(
            sys(&mut vuc, &reached(AppMode::VisualOff), now),
            [Action::Host(GuestMessage::Reached(AppMode::VisualOff))]
        );
        assert_eq!(vuc.mode(), AppMode::VisualOff, "stays in VisualOff until BSI standby");

        // BSI transitions PHASE_VIE to Standby -> normal shutdown (01 02 01).
        assert_eq!(
            vuc.host_message(&HostMessage::LifePhase(LifePhase::Standby), now),
            asked(AppMode::Shutdown)
        );
        assert!(vuc.is_shutting_down());

        // SoC acknowledges shutdown at +15 s (past the 13 s LVDS down window) -> PowerOff.
        let t_lvds = now + LVDS_DOWN_TIMEOUT;
        assert_eq!(vuc.timer(t_lvds, SystemTime::UNIX_EPOCH), []);
        assert_eq!(
            sys(&mut vuc, &reached(AppMode::Shutdown), t_lvds + Duration::from_secs(2)),
            [
                Action::Host(GuestMessage::Reached(AppMode::Shutdown)),
                Action::Host(GuestMessage::PowerOff),
            ]
        );
        assert_eq!(vuc.host_message(&ON, t_lvds), [], "the power is gone");
    }

    #[test]
    fn fast_shutdown_sends_01_11_and_honors_c1_12_00_or_twelve_second_timeout() {
        let now = Instant::now();
        let mut vuc = booted(now);
        assert_eq!(
            vuc.host_message(&HostMessage::FastShutdown, now),
            [
                Action::send(VucDevice::Sys, sys::fast_shutdown_frame()),
                Action::Host(GuestMessage::Mode(AppMode::Shutdown)),
            ]
        );
        assert_eq!(
            sys(&mut vuc, &wrote_frame(&[0xc1, 0x12, 0x00]), now + Duration::from_secs(3)),
            [Action::Host(GuestMessage::PowerOff)]
        );

        let mut vuc2 = booted(now);
        vuc2.host_message(&HostMessage::FastShutdown, now);
        assert_eq!(
            vuc2.timer(now + FAST_SHUTDOWN_TIMEOUT, SystemTime::UNIX_EPOCH),
            [Action::Host(GuestMessage::PowerOff)]
        );
    }

    #[test]
    fn economy_mode_emits_01_0b_popup_and_guest_messages() {
        let now = Instant::now();
        let mut vuc = booted(now);
        assert_eq!(sys(&mut vuc, &wrote_frame(&[0xc1, 0x0f, 0x01]), now), []);
        assert_eq!(
            vuc.host_message(&HostMessage::ElectricalNetwork(ElectricalNetwork::Economy), now),
            [
                Action::send(VucDevice::Sys, Popup::ModeEco.frame(true)),
                Action::Host(GuestMessage::Popup { popup: Popup::ModeEco, open: true }),
            ]
        );
        assert_eq!(
            vuc.timer(now + POPUP_DURATION, SystemTime::UNIX_EPOCH),
            [
                Action::send(VucDevice::Sys, Popup::ModeEco.frame(false)),
                Action::Host(GuestMessage::Popup { popup: Popup::ModeEco, open: false }),
                Action::send(VucDevice::Sys, AppMode::VisualOff.frame()),
                Action::Host(GuestMessage::Mode(AppMode::VisualOff)),
            ]
        );
    }

    #[test]
    fn unacknowledged_normal_shutdown_escalates_to_fast_shutdown_then_power_off() {
        let start = Instant::now();
        let mut vuc = booted(start);
        vuc.host_message(&HostMessage::LifePhase(LifePhase::Standby), start);
        let at_100 = start + NORMAL_SHUTDOWN_TIMEOUT;
        assert_eq!(
            vuc.timer(at_100, SystemTime::UNIX_EPOCH),
            [
                Action::send(VucDevice::Sys, sys::fast_shutdown_frame()),
                Action::Host(GuestMessage::Mode(AppMode::Shutdown)),
            ]
        );
        assert_eq!(
            vuc.timer(at_100 + FAST_SHUTDOWN_TIMEOUT, SystemTime::UNIX_EPOCH),
            [Action::Host(GuestMessage::PowerOff)]
        );
    }

    #[test]
    fn ignition_back_on_in_visual_off_resumes_user_on() {
        let now = Instant::now();
        let mut vuc = booted(now);
        vuc.host_message(&OFF, now);
        sys(&mut vuc, &reached(AppMode::VisualOff), now);
        assert_eq!(vuc.host_message(&ON, now), asked(AppMode::UserOn));
    }

    #[test]
    fn frames_the_vuc_doesnt_answer_go_to_the_host_by_device() {
        let now = Instant::now();
        let mut vuc = booted(now);
        assert_eq!(
            sys(&mut vuc, &wrote_frame(&[0xc1, 0x0c, 42]), now),
            [wrote(VucDevice::Sys, &[0xc1, 0x0c, 42])]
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
        let mut vuc = booted(now);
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
        let mut vuc = booted(now);
        let press = key_frame(Key::WheelMute, Press::Press);
        assert_eq!(
            vuc.host_message(&HostMessage::Key { key: Key::WheelMute, down: true }, now),
            [Action::send(VucDevice::Key, press.clone()), Action::send(VucDevice::Key2, press)]
        );
        assert_eq!(vuc.deadline(), Some(now + LONG_PRESS));
        assert_eq!(vuc.timer(now + LONG_PRESS, SystemTime::UNIX_EPOCH).len(), 2, "the long press");
        let turn = HostMessage::Turn { rotary: Rotary::Volume, steps: 1 };
        assert_eq!(vuc.host_message(&turn, now).len(), 2);
    }

    #[test]
    fn keys_held_by_a_host_that_goes_are_released() {
        let now = Instant::now();
        let mut vuc = booted(now);
        vuc.host_message(&HostMessage::Key { key: Key::Menu, down: true }, now);
        vuc.host_message(&HostMessage::Key { key: Key::Phone, down: true }, now);
        vuc.timer(now + LONG_PRESS, SystemTime::UNIX_EPOCH);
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

    #[test]
    fn soc_ready_timeout_starts_at_base_running_and_resets_on_expiry() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        assert_eq!(vuc.deadline(), None);
        assert!(vuc.soc_state(SocState::BaseRunning, now).is_empty());
        assert_eq!(vuc.deadline(), Some(now + SOC_READY_TIMEOUT));
        assert!(matches!(
            vuc.timer(now + SOC_READY_TIMEOUT, SystemTime::UNIX_EPOCH).as_slice(),
            [Action::Reset { .. }]
        ));
    }

    #[test]
    fn network_silence_does_not_fabricate_bsi_phase_vie_on_can() {
        let now = Instant::now();
        let mut vuc = booted(now);
        let ready = [0x42, 0x00, 0x00, 0x00, 0x00, 0x01];
        vuc.device_event(VucDevice::Can, &wrote_frame(&ready), now);

        vuc.host_message(&HostMessage::LifePhase(LifePhase::SwitchToStandby), now);
        sys(&mut vuc, &reached(AppMode::VisualOff), now);
        let actions = vuc.timer(now + crate::power::NTW_SILENCE_TIMEOUT, SystemTime::UNIX_EPOCH);
        assert_eq!(actions, asked(AppMode::Shutdown));
        assert_eq!(vuc.vehicle().life_phase, LifePhase::SwitchToStandby);
    }

    #[test]
    fn greeting_an_already_powered_off_vuc_reports_power_off_immediately() {
        let now = Instant::now();
        let mut vuc = booted(now);
        vuc.host_message(&HostMessage::FastShutdown, now);
        assert_eq!(
            sys(&mut vuc, &wrote_frame(&[0xc1, 0x12]), now),
            [Action::Host(GuestMessage::PowerOff)]
        );
        assert_eq!(
            vuc.host_message(&HostMessage::Hello { version: VERSION }, now),
            [
                Action::Host(GuestMessage::Hello { version: VERSION }),
                Action::Host(GuestMessage::Mode(AppMode::Shutdown)),
                Action::Host(GuestMessage::PowerOff),
            ]
        );
    }

    #[test]
    fn radio_toggle_edge_is_detected_by_level_comparison_so_resync_is_idempotent() {
        let now = Instant::now();
        let mut vuc = booted(now);
        vuc.host_message(&OFF, now);
        sys(&mut vuc, &reached(AppMode::VisualOff), now);

        // Resending the same level (false -> false) is a no-op.
        assert_eq!(vuc.host_message(&HostMessage::RadioToggle { active: false }, now), []);
        // Level change (false -> true) wakes VisualOff -> UserOn.
        assert_eq!(
            vuc.host_message(&HostMessage::RadioToggle { active: true }, now),
            asked(AppMode::UserOn)
        );
        sys(&mut vuc, &reached(AppMode::UserOn), now);
        // Resyncing the same level (true -> true) does not toggle back to VisualOff.
        assert_eq!(vuc.host_message(&HostMessage::RadioToggle { active: true }, now), []);
        // Next press flips true -> false and returns to VisualOff.
        assert_eq!(
            vuc.host_message(&HostMessage::RadioToggle { active: false }, now),
            asked(AppMode::VisualOff)
        );
    }

    #[test]
    fn bsi_snapshot_applies_all_signals_in_one_vehicle_change() {
        let now = Instant::now();

        // Parked knob wake: single snapshot transitions from Vehicle::default() into UserOn.
        let mut knob_vuc = Vuc::new(now);
        assert!(
            knob_vuc
                .host_message(
                    &HostMessage::Bsi {
                        life_phase: LifePhase::Wakeup,
                        ignition: Ignition::Off,
                        shutdown_media: false,
                        electrical_network: ElectricalNetwork::Normal,
                        radio_toggle: true,
                    },
                    now,
                )
                .is_empty()
        );
        assert_eq!(sys(&mut knob_vuc, &soc_ready(), now), asked(AppMode::UserOn));
        sys(&mut knob_vuc, &reached(AppMode::UserOn), now);
        // Re-sending the identical snapshot on link reconnect is a no-op.
        assert!(
            knob_vuc
                .host_message(
                    &HostMessage::Bsi {
                        life_phase: LifePhase::Wakeup,
                        ignition: Ignition::Off,
                        shutdown_media: false,
                        electrical_network: ElectricalNetwork::Normal,
                        radio_toggle: true,
                    },
                    now,
                )
                .is_empty()
        );

        // Parked door wake: single snapshot boots silently into VisualOff.
        let mut door_vuc = Vuc::new(now);
        assert!(
            door_vuc
                .host_message(
                    &HostMessage::Bsi {
                        life_phase: LifePhase::Wakeup,
                        ignition: Ignition::Off,
                        shutdown_media: false,
                        electrical_network: ElectricalNetwork::Normal,
                        radio_toggle: false,
                    },
                    now,
                )
                .is_empty()
        );
        assert_eq!(sys(&mut door_vuc, &soc_ready(), now), asked(AppMode::VisualOff));
    }

    #[test]
    fn car_clock_broadcasts_on_ready_and_ticks_at_one_hz_until_shutdown_or_power_off() {
        use std::time::UNIX_EPOCH;

        // 2026-12-31 23:59:59 UTC (+01:00 -> 2027-01-01 00:59)
        let utc = UNIX_EPOCH + Duration::from_secs(1_798_761_599);
        let start = Instant::now();
        let mut vuc = booted(start).with_utc_offset(3600);
        assert_eq!(vuc.deadline(), None, "quiet until CAN plug-in announces itself");

        let ready = wrote_frame(&[0x42, 0, 0, 0, 0, 1]);
        assert_eq!(
            vuc.device_event(VucDevice::Can, &ready, start).len(),
            Vehicle::default().frames().len()
        );
        assert_eq!(vuc.deadline(), Some(start), "initial clock tick is immediately due");

        let expected_initial = can::clock_frame(DateTime {
            year: 2027,
            month: 1,
            day: 1,
            hour: 0,
            minute: 59,
            hour_24: true,
        })
        .unwrap();
        assert_eq!(
            vuc.timer(start, utc),
            [Action::send(VucDevice::Can, expected_initial)],
            "first broadcast uses Action::Send so it is logged once when armed"
        );
        assert_eq!(vuc.deadline(), Some(start + can::CLOCK_PERIOD));

        // Before 1 s elapses, timer emits nothing.
        assert!(vuc.timer(start + Duration::from_millis(500), utc).is_empty());

        // Advance wall clock by 60 s across 01:00 and simulate a 5 s pause (must not burst).
        let later = start + Duration::from_secs(5);
        let expected_later = can::clock_frame(DateTime {
            year: 2027,
            month: 1,
            day: 1,
            hour: 1,
            minute: 0,
            hour_24: true,
        })
        .unwrap();
        assert_eq!(
            vuc.timer(later, utc + Duration::from_secs(60)),
            [Action::SendPeriodic { device: VucDevice::Can, frame: expected_later }],
            "subsequent ticks use Action::SendPeriodic"
        );
        assert_eq!(vuc.deadline(), Some(later + can::CLOCK_PERIOD), "scheduled from now, no burst");

        // CAN plug-in shutdown stops the clock broadcast.
        vuc.device_event(VucDevice::Can, &wrote_frame(&[0x42, 0x0d]), later);
        assert_eq!(vuc.deadline(), None);
        assert!(vuc.timer(later + Duration::from_secs(10), utc).is_empty());

        // Re-readying re-arms it (logging once again), and PowerMachine power-off stops it permanently.
        assert!(!vuc.device_event(VucDevice::Can, &ready, later).is_empty());
        assert_eq!(vuc.deadline(), Some(later));
        assert!(matches!(vuc.timer(later, utc)[..], [Action::Send { device: VucDevice::Can, .. }]));
        vuc.host_message(&HostMessage::FastShutdown, later);
        assert_eq!(
            sys(&mut vuc, &wrote_frame(&[0xc1, 0x12]), later),
            [Action::Host(GuestMessage::PowerOff)]
        );
        assert_eq!(vuc.deadline(), None);
        assert!(vuc.timer(later + Duration::from_secs(10), utc).is_empty());

        // Ready arriving after power-off does not re-arm the clock.
        vuc.device_event(VucDevice::Can, &ready, later);
        assert_eq!(vuc.deadline(), None);
    }

    #[test]
    fn car_clock_retries_without_spinning_on_invalid_utc_and_stops_on_shutdown_timeout() {
        use std::time::UNIX_EPOCH;

        let valid_utc = UNIX_EPOCH + Duration::from_secs(1_798_761_599);
        let start = Instant::now();
        let mut vuc = booted(start);
        let ready = wrote_frame(&[0x42, 0, 0, 0, 0, 1]);
        vuc.device_event(VucDevice::Can, &ready, start);

        // Pre-2000 wall clock emits nothing, advances deadline (no spin), and keeps Armed state.
        assert!(vuc.timer(start, UNIX_EPOCH).is_empty());
        let second = start + can::CLOCK_PERIOD;
        assert_eq!(vuc.deadline(), Some(second));
        assert!(matches!(
            vuc.timer(second, valid_utc)[..],
            [Action::Send { device: VucDevice::Can, .. }]
        ));

        // Fast-shutdown timeout expiring at the exact same instant as a clock tick emits PowerOff only.
        vuc.host_message(&HostMessage::FastShutdown, second);
        let shutdown_due = second + FAST_SHUTDOWN_TIMEOUT;
        assert_eq!(vuc.timer(shutdown_due, valid_utc), [Action::Host(GuestMessage::PowerOff)]);
        assert_eq!(vuc.deadline(), None);
    }
}
