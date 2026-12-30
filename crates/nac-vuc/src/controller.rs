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

use std::time::Instant;

use crate::audio;
use crate::can::{self, Vehicle};
use crate::cuse_device::DeviceEvent;
use crate::devices::{self, VucDevice};
use crate::keys::{Key, KeyEvent, Keypad, Press, rotary_frames};
use crate::lifesign::SocState;
use crate::power::{PowerEvent, PowerMachine, PowerOutput};
use crate::protocol::{GuestMessage, HostMessage, VERSION};
use crate::sys::{self, AppMode};
use crate::{swl, tra};

/// The devices that carry the key channel: the HMI reads `vuc_key`, the audio adapter `vuc_key2`,
/// and `vuc_key3` is a third independent copy left free by the stock firmware.
const KEY_DEVICES: [VucDevice; 3] = [VucDevice::Key, VucDevice::Key2, VucDevice::Key3];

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
    /// Enable or disable host PC microphone capture in the guest audio driver.
    Microphone { enabled: bool },
    /// Tell the debug console's tty how large the terminal on it is, in characters.
    ConsoleSize { rows: u16, cols: u16 },
    /// Reset the SoC because a VUC power/lifecycle watchdog expired or the user released a VUC
    /// reset key (`Phone` `VVLP` / `Source` `VLP`); becomes a log entry under `--watchdog log`.
    Reset { reason: &'static str },
    /// Write a diagnostic notice to the VUC daemon's journal.
    Log(&'static str),
}

impl Action {
    fn send(device: VucDevice, frame: Vec<u8>) -> Self {
        Action::Send { device, frame }
    }
}

/// Base offset added to the VUC's CAN clock (`02 0a` / `02 03`) so the translated offset
/// (`vuc_ms - soc_ms`) stays positive and strictly smaller than subsequent VUC timestamps even if
/// the VUC daemon starts long after kernel boot.
const CAN_CLOCK_EPOCH_MS: u32 = 0x4000_0000;

/// Lifecycle of the sensor framework's CAN plug-in session on `/dev/vuc_can`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CanSession {
    /// Plug-in has not announced readiness (or has shut down).
    Offline,
    /// Plug-in is listening, using untimestamped `02 01` frames only.
    Ready,
    /// Plug-in has received `02 0a` clock synchronization for this session and expects `02 03`
    /// timestamps on dead-reckoning frames (`0x0F6`, `0x0E6`).
    TimeSynced,
}

impl CanSession {
    const fn is_ready(self) -> bool {
        !matches!(self, Self::Offline)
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
    /// State of the sensor framework's CAN plug-in session.
    can: CanSession,
    /// Startup reached its full operational target (safe for immediate normal shutdown).
    operational: bool,
    /// Guest sound driver is currently capturing from the host PC microphone.
    mic_capturing: bool,
    keypad: Keypad,
}

impl Vuc {
    /// A VUC powered up at `now` (`OPTION_SHUTDOWN_MEDIA_EVO` off, parked with ignition on).
    pub fn new(now: Instant) -> Self {
        Self {
            started: now,
            power: PowerMachine::new(false),
            vehicle: Vehicle::default(),
            can: CanSession::Offline,
            operational: false,
            mic_capturing: false,
            keypad: Keypad::default(),
        }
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

    /// Records that the guest reached its full operational startup target and notifies the host
    /// once (subsequent calls are no-ops; future greetings replay [`GuestMessage::Operational`]).
    pub fn mark_operational(&mut self) -> Vec<Action> {
        if self.operational {
            return Vec::new();
        }
        self.operational = true;
        vec![Action::Host(GuestMessage::Operational)]
    }

    /// Updates whether the guest sound driver is capturing from the host PC microphone and
    /// notifies the host on transitions (future greetings replay when `capturing` is true).
    pub fn set_mic_capturing(&mut self, capturing: bool) -> Vec<Action> {
        if self.mic_capturing == capturing {
            return Vec::new();
        }
        self.mic_capturing = capturing;
        vec![Action::Host(GuestMessage::Microphone { capturing })]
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
        [self.power.deadline(), self.keypad.deadline()].into_iter().flatten().min()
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
                let mut actions = vec![Action::Host(GuestMessage::Hello { version: VERSION })];
                if let Some(mode) = self.power.requested_mode() {
                    actions.push(Action::Host(GuestMessage::Mode(mode)));
                }
                if let Some(popup) = self.power.active_popup() {
                    actions.push(Action::Host(GuestMessage::Popup { popup, open: true }));
                }
                if self.operational {
                    actions.push(Action::Host(GuestMessage::Operational));
                }
                if self.mic_capturing {
                    actions.push(Action::Host(GuestMessage::Microphone { capturing: true }));
                }
                if self.power.is_powered_off() {
                    actions.push(Action::Host(GuestMessage::PowerOff));
                }
                actions
            }
            HostMessage::Clock(bytes) => {
                if !self.can.is_ready() || self.power.is_powered_off() {
                    return Vec::new();
                }
                vec![Action::SendPeriodic {
                    device: VucDevice::Can,
                    frame: can::bus_frame(can::CLOCK_FRAME, &bytes),
                }]
            }
            HostMessage::Climate(climate) => {
                self.vehicle.climate = climate;
                self.vehicle_frames(now)
            }
            HostMessage::Aids(aids) => {
                self.vehicle.aids = aids;
                self.vehicle_frames(now)
            }
            HostMessage::AidFaults(faults) => {
                self.vehicle.aid_faults = faults;
                self.vehicle_frames(now)
            }
            HostMessage::Driving(driving) => {
                self.vehicle.apply_driving(driving);
                self.driving_frames(now)
            }
            HostMessage::Settings(settings) => {
                self.vehicle.settings = settings;
                self.vehicle_frames(now)
            }
            HostMessage::OutsideTemperature(value) => {
                self.vehicle.outside_temperature = value;
                self.vehicle_frames(now)
            }
            HostMessage::Language(language) => {
                self.vehicle.language = language;
                self.vehicle_frames(now)
            }
            HostMessage::ClusterTheme(theme) => {
                self.vehicle.cluster_themes.current = theme;
                self.vehicle_frames(now)
            }
            HostMessage::ClusterDisplay(mode) => {
                self.vehicle.cluster_display = mode;
                self.vehicle_frames(now)
            }
            HostMessage::Bsi {
                life_phase,
                ignition,
                shutdown_media,
                electrical_network,
                radio_toggle,
            } => self.update_vehicle(now, |v| {
                v.life_phase = life_phase;
                v.set_ignition(ignition);
                v.shutdown_media = shutdown_media;
                v.electrical_network = electrical_network;
                v.radio_toggle = radio_toggle;
            }),
            HostMessage::Ignition(ignition) => {
                self.update_vehicle(now, |v| v.set_ignition(ignition))
            }
            HostMessage::LifePhase(phase) => self.update_vehicle(now, |v| v.life_phase = phase),
            HostMessage::ShutdownMedia { active } => {
                self.update_vehicle(now, |v| v.shutdown_media = active)
            }
            HostMessage::BlackPanel { active } => {
                self.vehicle.black_panel = active;
                self.vehicle_frames(now)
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
            HostMessage::Microphone { enabled } => vec![Action::Microphone { enabled }],
            HostMessage::ConsoleSize { rows, cols } => vec![Action::ConsoleSize { rows, cols }],
            HostMessage::Key { key, down } => {
                let events = self.keypad.switch(key, down, now);
                self.dispatch_keys(events)
            }
            HostMessage::Turn { rotary, steps } => to_key_devices(rotary_frames(rotary, steps)),
        }
    }

    /// The host has gone: the keys it held are released, host microphone forwarding is disabled,
    /// and any moving vehicle state returns cleanly to parked so the firmware never stays stuck at
    /// speed without a host. Intentionally bypasses [`dispatch_keys`](Self::dispatch_keys) so a
    /// link drop never triggers a user reset or manual SPY dump.
    pub fn host_gone(&mut self, now: Instant) -> Vec<Action> {
        let mut actions =
            to_key_devices(self.keypad.release_all(now).into_iter().map(KeyEvent::frame));
        actions.push(Action::Microphone { enabled: false });
        if self.vehicle.reset_driving_to_parked() {
            actions.extend(self.driving_frames(now));
        }
        actions
    }

    /// Acts on any expired deadlines.
    pub fn timer(&mut self, now: Instant) -> Vec<Action> {
        let events = self.keypad.timer(now);
        let mut actions = self.dispatch_keys(events);
        actions.extend(self.step_power(|power, _| power.timer(now)));
        actions
    }

    /// Sends classified key events to all three key devices and triggers VUC-owned special holds.
    ///
    /// Both special holds act **on release** (`Press::VeryLong` / `Press::VeryVeryLong`), matching
    /// `Vuc.bin`: `Drive` `VLP`/`VVLP` or `Menu` `VLP` requests a manual SEM spy on `vuc_tra`;
    /// `Phone` `VVLP` or `Source` `VLP` triggers a VUC user reset of the SoC (`Source` `VVLP` is
    /// left for SEM `DIAGNOSIS_0007`). Releasing a user reset key while already powered off is
    /// logged and ignored instead of resetting.
    fn dispatch_keys(&self, events: Vec<KeyEvent>) -> Vec<Action> {
        let mut actions = to_key_devices(events.iter().copied().map(KeyEvent::frame));
        for event in events {
            match (event.key, event.press) {
                (Key::Drive, Press::VeryLong | Press::VeryVeryLong)
                | (Key::Menu, Press::VeryLong) => {
                    if !self.power.is_powered_off() {
                        actions.push(Action::send(VucDevice::Tra, tra::create_manual_spy()));
                    }
                }
                (Key::Phone, Press::VeryVeryLong) | (Key::Source, Press::VeryLong) => {
                    if self.power.is_powered_off() {
                        actions.push(Action::Log(
                            "user reset key released while powered off: ignored",
                        ));
                    } else {
                        actions.push(Action::Reset { reason: "user reset key held" });
                    }
                }
                _ => {}
            }
        }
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
        actions.extend(self.vehicle_frames(now));
        actions
    }

    fn firmware_wrote(&mut self, device: VucDevice, frame: &[u8], now: Instant) -> Vec<Action> {
        let channel = frame.first().map_or(0, |first| first & devices::CHANNEL_BITS);
        let answered = match channel {
            sys::CHANNEL => return self.lifecycle_frame(device, frame, now),
            can::CHANNEL if device == VucDevice::Can => return self.can_frame(device, frame, now),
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
                self.vehicle.reset_cluster_request();
                self.can = CanSession::Ready;
                self.vehicle_frames(now)
            }
            Some(can::FirmwareFrame::Shutdown) => {
                self.can = CanSession::Offline;
                vec![Action::Host(GuestMessage::CanShutdown)]
            }
            Some(can::FirmwareFrame::Transmit { kind, id, data }) => {
                let live = self.can.is_ready() && kind == can::Transmission::Standard;
                if !live && can::is_switch_command(id) {
                    // Preserve diagnostic traffic without presenting it as a physical button.
                    return vec![wrote(device, frame)];
                }
                let mut actions = Vec::new();
                if live && let Some(reply) = self.vehicle.cluster_reply(id, &data) {
                    actions.extend(reply.map(|frame| Action::send(device, frame)));
                    actions.push(Action::Host(GuestMessage::ClusterTheme(
                        self.vehicle.cluster_themes.current,
                    )));
                }
                actions.push(Action::Host(GuestMessage::Can { id, data }));
                actions
            }
            None => vec![wrote(device, frame)],
        }
    }

    /// The vehicle's CAN frames, if the sensor framework is listening.
    fn vehicle_frames(&self, now: Instant) -> Vec<Action> {
        if !self.can.is_ready() {
            return Vec::new();
        }
        let timestamp = (self.can == CanSession::TimeSynced).then(|| self.can_timestamp_ms(now));
        self.vehicle
            .frames_at(timestamp)
            .into_iter()
            .map(|frame| Action::send(VucDevice::Can, frame))
            .collect()
    }

    /// Periodic driving-only CAN/VUC frames, emitted without per-tick log spam.
    ///
    /// Sends the one-shot CAN clock-synchronization frame (`02 0a`) before the first timestamped
    /// driving burst of a CAN plug-in session so the guest translates `02 03` timestamps onto its
    /// monotonic clock.
    fn driving_frames(&mut self, now: Instant) -> Vec<Action> {
        if !self.can.is_ready() || self.power.is_powered_off() {
            return Vec::new();
        }
        let timestamp_ms = self.can_timestamp_ms(now);
        let frames = self.vehicle.driving_frames(timestamp_ms);
        if frames.is_empty() {
            return Vec::new();
        }
        let mut actions = Vec::new();
        if self.can == CanSession::Ready {
            self.can = CanSession::TimeSynced;
            actions.push(Action::send(VucDevice::Can, can::time_sync_frame(timestamp_ms)));
        }
        actions.extend(
            frames.into_iter().map(|frame| Action::SendPeriodic { device: VucDevice::Can, frame }),
        );
        actions
    }

    fn can_timestamp_ms(&self, now: Instant) -> u32 {
        CAN_CLOCK_EPOCH_MS.wrapping_add(self.clock(now))
    }

    fn power_event(&mut self, event: PowerEvent<'_>, now: Instant) -> Vec<Action> {
        self.step_power(|power, vehicle| power.handle(vehicle, event, now))
    }

    fn step_power(
        &mut self,
        step: impl FnOnce(&mut PowerMachine, &Vehicle) -> Vec<PowerOutput>,
    ) -> Vec<Action> {
        let before = self.power.boot_mode();
        let outputs = step(&mut self.power, &self.vehicle);
        let mut actions = self.apply_power(outputs);
        if let (Some(was), Some(now_mode)) = (before, self.power.boot_mode())
            && now_mode != was
        {
            actions.push(Action::Host(GuestMessage::Mode(now_mode)));
        }
        actions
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
fn to_key_devices(frames: impl IntoIterator<Item = Vec<u8>>) -> Vec<Action> {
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
    use crate::keys::{
        Key, LONG_PRESS, MAINTAINED_PRESS, Press, Rotary, VERY_LONG_PRESS, VERY_VERY_LONG_PRESS,
        key_frame,
    };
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
    fn the_host_is_greeted_with_the_mode_once_requested() {
        let now = Instant::now();
        let mut booting = Vuc::new(now);
        assert_eq!(
            booting.host_message(&HostMessage::Hello { version: 1 }, now),
            [Action::Host(GuestMessage::Hello { version: VERSION })],
            "no premature mode while Booting before soc_ready"
        );
        let mut vuc = booted(now);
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
        assert_eq!(vuc.timer(t_lvds), []);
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
        assert_eq!(vuc2.timer(now + FAST_SHUTDOWN_TIMEOUT), [Action::Host(GuestMessage::PowerOff)]);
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
            vuc.timer(now + POPUP_DURATION),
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
            vuc.timer(at_100),
            [
                Action::send(VucDevice::Sys, sys::fast_shutdown_frame()),
                Action::Host(GuestMessage::Mode(AppMode::Shutdown)),
            ]
        );
        assert_eq!(
            vuc.timer(at_100 + FAST_SHUTDOWN_TIMEOUT),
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
    fn only_standard_switch_commands_on_the_live_bus_reach_the_bsi() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        let mut send = |frame: &[u8]| vuc.device_event(VucDevice::Can, &wrote_frame(frame), now);
        for id in [0x15bu16, 0x1a9, 0x329, 0x364] {
            let [hi, lo] = id.to_be_bytes();
            let mut frame = [0x42, 1, hi, lo, 8, 0, 4, 0, 0, 0, 0, 0, 0];
            assert_eq!(send(&frame), [wrote(VucDevice::Can, &frame)]);
            send(&[0x42, 0, 0, 0, 0, 1]);
            assert_eq!(
                send(&frame),
                [Action::Host(GuestMessage::Can { id, data: frame[5..].to_vec() })]
            );
            frame[1] = 2;
            assert_eq!(send(&frame), [wrote(VucDevice::Can, &frame)]);
            assert_eq!(send(&[0x42, 0x0d]), [Action::Host(GuestMessage::CanShutdown)]);
        }
    }

    #[test]
    fn restored_climate_reaches_the_first_announcement() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        let greeting = HostMessage::parse("climate 0200004d0d000000 off").unwrap().unwrap();
        vuc.host_message(&greeting, now);
        let ready = wrote_frame(&[0x42, 0, 0, 0, 0, 1]);
        let frames = vuc.device_event(VucDevice::Can, &ready, now);
        for (id, data) in [(0x350, [2, 0, 0, 0x4d, 13, 0, 0, 0]), (0x3d0, [0, 0, 0, 2, 0, 0, 0, 0])]
        {
            assert!(frames.contains(&Action::send(VucDevice::Can, can::bus_frame(id, &data))));
        }
    }

    #[test]
    fn restored_switches_reach_the_first_announcement() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        let aids = can::DrivingAids { high_beam: true, ..Default::default() };
        let settings = can::VehicleSettings { cornering_lights: false, ..Default::default() };
        vuc.host_message(&HostMessage::Aids(aids), now);
        vuc.host_message(&HostMessage::Settings(settings), now);
        let ready = wrote_frame(&[0x42, 0, 0, 0, 0, 1]);
        let frames = vuc.device_event(VucDevice::Can, &ready, now);
        for (id, data) in
            [(0x227, [0, 0, 1, 0x10, 0x10, 0, 0, 0]), (0x260, [0x88, 4, 1, 0x88, 0x30, 4, 0x12, 0])]
        {
            assert!(frames.contains(&Action::send(VucDevice::Can, can::bus_frame(id, &data))));
        }
    }

    #[test]
    fn the_bsi_reports_the_outside_temperature_on_can_ready_and_when_it_changes() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        let frame = |value| {
            Action::send(
                VucDevice::Can,
                can::bus_frame(0x0f6, &[8, 59, 1, 0x86, 0xa0, 0, value, 0]),
            )
        };
        assert!(vuc.host_message(&HostMessage::OutsideTemperature(-7), now).is_empty());
        let ready = wrote_frame(&[0x42, 0, 0, 0, 0, 1]);
        assert!(vuc.device_event(VucDevice::Can, &ready, now).contains(&frame(66)));
        assert!(vuc.host_message(&HostMessage::OutsideTemperature(31), now).contains(&frame(142)));
    }

    #[test]
    fn language_changes_reach_the_can_plugin_as_soon_as_it_listens() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        let english = HostMessage::Language(can::Language::English);
        assert!(vuc.host_message(&english, now).is_empty());
        let ready = wrote_frame(&[0x42, 0, 0, 0, 0, 1]);
        let settings = |byte| {
            let mut data = can::VehicleSettings::default().snapshot();
            data[0] = byte;
            Action::send(VucDevice::Can, can::bus_frame(0x260, &data))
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
        let display = |byte: u8| {
            Action::send(
                VucDevice::Can,
                can::bus_frame(0x2d7, &[byte | 0x01, 0xc8, 0x50, 0, 0, 0, 0, 0]),
            )
        };
        assert!(vuc.device_event(VucDevice::Can, &ready, now).contains(&display(0x04)));
        let off = HostMessage::ClusterDisplay(can::ClusterDisplayMode::NoVideo);
        assert!(vuc.host_message(&off, now).contains(&display(0x00)));
    }

    fn theme_request(theme: u8) -> DeviceEvent {
        wrote_frame(&[0x42, 1, 2, 0xe9, 8, theme, 4, 0x50, 0, 0, 0, 0, 0])
    }

    fn cluster_command(byte: u8) -> DeviceEvent {
        wrote_frame(&[0x42, 1, 1, 0xa9, 8, 0, 0x7f, 0xff, 0, 0xff, 0, byte, 0])
    }

    #[test]
    fn invalid_theme_messages_and_a_new_greeting_discard_pending_requests() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        let ready = wrote_frame(&[0x42, 0, 0, 0, 0, 1]);
        vuc.device_event(VucDevice::Can, &ready, now);
        let mut send = |event| vuc.device_event(VucDevice::Can, &event, now);
        for invalid in [
            theme_request(0),
            theme_request(9),
            cluster_command(0x50),
            wrote_frame(&[0x42, 1, 2, 0xe9, 1, 1]),
            wrote_frame(&[0x42, 1, 1, 0xa9, 1, 0x70]),
        ] {
            assert_eq!(send(theme_request(1)).len(), 1);
            assert_eq!(send(invalid).len(), 1);
            assert_eq!(send(cluster_command(0x70)).len(), 1, "no pending request");
        }
        send(theme_request(1));
        assert!(send(ready).contains(&Action::send(
            VucDevice::Can,
            can::bus_frame(0x217, &[0, 0, 0, 0, 0, 0, 0, 3])
        )));
        assert_eq!(send(cluster_command(0x70)).len(), 1);
    }

    #[test]
    fn cluster_applies_only_a_confirmed_theme_and_preserves_video_mode() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        let full = HostMessage::ClusterDisplay(can::ClusterDisplayMode::FullScreen);
        vuc.host_message(&full, now);
        let ready = wrote_frame(&[0x42, 0, 0, 0, 0, 1]);
        vuc.device_event(VucDevice::Can, &ready, now);
        let mut send = |event| vuc.device_event(VucDevice::Can, &event, now);
        let reply = |id, bytes: [u8; 8]| Action::send(VucDevice::Can, can::bus_frame(id, &bytes));
        for theme in [1, 8, 2] {
            send(theme_request(theme));
            assert_eq!(
                send(cluster_command(0x70)),
                [
                    reply(0x217, [0, 0, 0, 0, 0, 0, 0, theme]),
                    reply(0x2d7, [0x25, 0xc8, 0x50, 0, 0, 0, 0, 0]),
                    reply(0x2d7, [0x05, 0xc8, 0x50, 0, 0, 0, 0, 0]),
                    Action::Host(GuestMessage::ClusterTheme(
                        can::ClusterTheme::new(theme).unwrap()
                    )),
                    Action::Host(GuestMessage::Can {
                        id: 0x1a9,
                        data: vec![0, 0x7f, 0xff, 0, 0xff, 0, 0x70, 0]
                    }),
                ]
            );
            assert_eq!(send(cluster_command(0x70)).len(), 1);
        }
    }

    #[test]
    fn restored_theme_is_in_the_first_cluster_announcement() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        let restore = HostMessage::ClusterTheme(can::ClusterTheme::new(4).unwrap());
        assert!(vuc.host_message(&restore, now).is_empty());
        let ready = wrote_frame(&[0x42, 0, 0, 0, 0, 1]);
        let announcement = vuc.device_event(VucDevice::Can, &ready, now);
        assert!(announcement.contains(&Action::send(
            VucDevice::Can,
            can::bus_frame(0x217, &[0, 0, 0, 0, 0, 0, 0, 4]),
        )));
    }

    #[test]
    fn only_standard_can_commands_reach_the_cluster() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        let mut send = |device, bytes: &[u8]| vuc.device_event(device, &wrote_frame(bytes), now);
        send(VucDevice::Can, &[0x42, 0, 0, 0, 0, 1]);
        send(VucDevice::Can, &[0x42, 1, 2, 0xe9, 8, 1, 0, 0, 0, 0, 0, 0, 0]);
        let command = |op| [0x42, op, 1, 0xa9, 8, 0, 0, 0, 0, 0, 0, 0x60, 0];
        send(VucDevice::Sys, &[0x42, 0, 0, 0, 0, 1]);
        send(VucDevice::Sys, &[0x42, 0x0d]);
        assert_eq!(send(VucDevice::Sys, &command(1)).len(), 1);
        assert_eq!(send(VucDevice::Can, &command(2)).len(), 1);
        assert_eq!(send(VucDevice::Can, &command(1)).len(), 5);
    }

    #[test]
    fn keys_reach_all_key_devices() {
        let now = Instant::now();
        let mut vuc = booted(now);
        let press = key_frame(Key::WheelMute, Press::Press);
        assert_eq!(
            vuc.host_message(&HostMessage::Key { key: Key::WheelMute, down: true }, now),
            [
                Action::send(VucDevice::Key, press.clone()),
                Action::send(VucDevice::Key2, press.clone()),
                Action::send(VucDevice::Key3, press),
            ]
        );
        assert!(vuc.device_event(VucDevice::Key3, &OPENED, now).is_empty(), "only sys greets");
        assert_eq!(vuc.deadline(), Some(now + MAINTAINED_PRESS));
        let maintained = vuc.timer(now + MAINTAINED_PRESS);
        for device in KEY_DEVICES {
            assert!(
                maintained
                    .contains(&Action::send(device, key_frame(Key::WheelMute, Press::Maintained)))
            );
            assert!(
                maintained
                    .contains(&Action::send(device, key_frame(Key::WheelMute, Press::Repeat)))
            );
        }
        let long_held = vuc.timer(now + LONG_PRESS);
        for device in KEY_DEVICES {
            assert!(
                long_held.contains(&Action::send(
                    device,
                    key_frame(Key::WheelMute, Press::LongWhileHeld)
                ))
            );
        }
        let turn = HostMessage::Turn { rotary: Rotary::Volume, steps: 1 };
        let expected_turn = rotary_frames(Rotary::Volume, 1).pop().unwrap();
        assert_eq!(
            vuc.host_message(&turn, now),
            KEY_DEVICES.map(|device| Action::send(device, expected_turn.clone()))
        );
    }

    #[test]
    fn keys_held_by_a_host_that_goes_are_released() {
        let now = Instant::now();
        let mut vuc = booted(now);
        vuc.host_message(&HostMessage::Key { key: Key::Menu, down: true }, now);
        vuc.host_message(&HostMessage::Key { key: Key::Phone, down: true }, now);
        vuc.timer(now + LONG_PRESS);
        vuc.host_message(&HostMessage::Key { key: Key::Menu, down: false }, now + LONG_PRESS);
        let gone = vuc.host_gone(now + LONG_PRESS);
        for press in [Press::Long, Press::LongAll, Press::Release, Press::MaintainedRelease] {
            let frame = key_frame(Key::Phone, press);
            for device in KEY_DEVICES {
                assert!(gone.contains(&Action::send(device, frame.clone())));
            }
        }
        assert_eq!(gone.last(), Some(&Action::Microphone { enabled: false }));
        assert_eq!(vuc.deadline(), None);
        assert_eq!(
            vuc.host_gone(now + LONG_PRESS),
            [Action::Microphone { enabled: false }],
            "nothing held any more; microphone stays muted on disconnect"
        );
        assert_eq!(vuc.mode(), AppMode::UserOn, "the ignition stays as it was");
    }

    #[test]
    fn drive_and_menu_very_long_holds_request_manual_spy_on_vuc_tra() {
        let now = Instant::now();
        let mut vuc = booted(now);
        let spy = Action::send(VucDevice::Tra, tra::create_manual_spy());

        // Drive LP (< 4 s) does NOT trigger SPY; Drive VLP (4–8 s) and VVLP (>= 8 s) DO.
        vuc.host_message(&HostMessage::Key { key: Key::Drive, down: true }, now);
        assert!(
            !vuc.host_message(
                &HostMessage::Key { key: Key::Drive, down: false },
                now + VERY_LONG_PRESS - Duration::from_millis(1)
            )
            .contains(&spy)
        );

        let t1 = now + Duration::from_secs(10);
        vuc.host_message(&HostMessage::Key { key: Key::Drive, down: true }, t1);
        assert!(
            vuc.host_message(
                &HostMessage::Key { key: Key::Drive, down: false },
                t1 + VERY_LONG_PRESS
            )
            .contains(&spy)
        );

        let t2 = now + Duration::from_secs(20);
        vuc.host_message(&HostMessage::Key { key: Key::Drive, down: true }, t2);
        assert!(
            vuc.host_message(
                &HostMessage::Key { key: Key::Drive, down: false },
                t2 + VERY_VERY_LONG_PRESS
            )
            .contains(&spy)
        );

        // Menu VLP triggers SPY; Menu VVLP does not (matching Vuc.bin).
        let t3 = now + Duration::from_secs(35);
        vuc.host_message(&HostMessage::Key { key: Key::Menu, down: true }, t3);
        assert!(
            vuc.host_message(
                &HostMessage::Key { key: Key::Menu, down: false },
                t3 + VERY_LONG_PRESS
            )
            .contains(&spy)
        );

        let t4 = now + Duration::from_secs(45);
        vuc.host_message(&HostMessage::Key { key: Key::Menu, down: true }, t4);
        assert!(
            !vuc.host_message(
                &HostMessage::Key { key: Key::Menu, down: false },
                t4 + VERY_VERY_LONG_PRESS
            )
            .contains(&spy)
        );
    }

    #[test]
    fn phone_vvlp_and_source_vlp_trigger_vuc_user_reset() {
        let now = Instant::now();
        let mut vuc = booted(now);
        let is_reset =
            |actions: &[Action]| actions.iter().any(|a| matches!(a, Action::Reset { .. }));

        // Phone VLP (7999 ms) does NOT reset; holding past 8000 ms emits VVLPW live without
        // resetting, and releasing at 8000 ms emits VVLP and triggers the reset.
        vuc.host_message(&HostMessage::Key { key: Key::Phone, down: true }, now);
        assert!(!is_reset(&vuc.host_message(
            &HostMessage::Key { key: Key::Phone, down: false },
            now + VERY_VERY_LONG_PRESS - Duration::from_millis(1),
        )));

        let t1 = now + Duration::from_secs(15);
        vuc.host_message(&HostMessage::Key { key: Key::Phone, down: true }, t1);
        assert!(
            !is_reset(&vuc.timer(t1 + VERY_VERY_LONG_PRESS)),
            "special reset hold acts on release, not while still held"
        );
        assert!(is_reset(&vuc.host_message(
            &HostMessage::Key { key: Key::Phone, down: false },
            t1 + VERY_VERY_LONG_PRESS,
        )));

        // Source LP (3999 ms) does NOT reset; Source VLP (4000 ms) resets on release.
        let t2 = now + Duration::from_secs(30);
        vuc.host_message(&HostMessage::Key { key: Key::Source, down: true }, t2);
        assert!(!is_reset(&vuc.host_message(
            &HostMessage::Key { key: Key::Source, down: false },
            t2 + VERY_LONG_PRESS - Duration::from_millis(1),
        )));

        let t3 = now + Duration::from_secs(40);
        vuc.host_message(&HostMessage::Key { key: Key::Source, down: true }, t3);
        assert!(!is_reset(&vuc.timer(t3 + VERY_LONG_PRESS)));
        assert!(is_reset(&vuc.host_message(
            &HostMessage::Key { key: Key::Source, down: false },
            t3 + VERY_LONG_PRESS,
        )));

        // Source VVLP (>= 8 s) does NOT reset (reserved for SEM DIAGNOSIS_0007 on Source faceplates).
        let t4 = now + Duration::from_secs(55);
        vuc.host_message(&HostMessage::Key { key: Key::Source, down: true }, t4);
        assert!(!is_reset(&vuc.host_message(
            &HostMessage::Key { key: Key::Source, down: false },
            t4 + VERY_VERY_LONG_PRESS,
        )));

        // Releasing a user reset key while powered off logs and ignores instead of resetting.
        let t5 = now + Duration::from_secs(70);
        vuc.host_message(&HostMessage::FastShutdown, t5);
        sys(&mut vuc, &wrote_frame(&[0xc1, 0x12]), t5);
        vuc.host_message(&HostMessage::Key { key: Key::Phone, down: true }, t5);
        let ignored = vuc.host_message(
            &HostMessage::Key { key: Key::Phone, down: false },
            t5 + VERY_VERY_LONG_PRESS,
        );
        assert!(!is_reset(&ignored));
        assert!(
            ignored.contains(&Action::Log("user reset key released while powered off: ignored"))
        );
    }

    #[test]
    fn soc_ready_timeout_starts_at_base_running_and_resets_on_expiry() {
        let now = Instant::now();
        let mut vuc = Vuc::new(now);
        assert_eq!(vuc.deadline(), None);
        assert!(vuc.soc_state(SocState::BaseRunning, now).is_empty());
        assert_eq!(vuc.deadline(), Some(now + SOC_READY_TIMEOUT));
        assert!(matches!(vuc.timer(now + SOC_READY_TIMEOUT).as_slice(), [Action::Reset { .. }]));
    }

    #[test]
    fn network_silence_does_not_fabricate_bsi_phase_vie_on_can() {
        let now = Instant::now();
        let mut vuc = booted(now);
        let ready = [0x42, 0x00, 0x00, 0x00, 0x00, 0x01];
        vuc.device_event(VucDevice::Can, &wrote_frame(&ready), now);

        vuc.host_message(&HostMessage::LifePhase(LifePhase::SwitchToStandby), now);
        sys(&mut vuc, &reached(AppMode::VisualOff), now);
        let actions = vuc.timer(now + crate::power::NTW_SILENCE_TIMEOUT);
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

        // Parked door wake: single snapshot switches the booting target to VisualOff and reports
        // `mode visual-off` to the host immediately (keeping the display dark before early splash)
        // without touching `/dev/vuc_sys` until `soc_ready`.
        let mut door_vuc = Vuc::new(now);
        assert_eq!(
            door_vuc.host_message(
                &HostMessage::Bsi {
                    life_phase: LifePhase::Wakeup,
                    ignition: Ignition::Off,
                    shutdown_media: false,
                    electrical_network: ElectricalNetwork::Normal,
                    radio_toggle: false,
                },
                now,
            ),
            [Action::Host(GuestMessage::Mode(AppMode::VisualOff))]
        );
        // A host reconnecting mid-silent-boot receives the pending `mode visual-off`.
        assert_eq!(
            door_vuc.host_message(&HostMessage::Hello { version: VERSION }, now),
            [
                Action::Host(GuestMessage::Hello { version: VERSION }),
                Action::Host(GuestMessage::Mode(AppMode::VisualOff)),
            ]
        );
        assert_eq!(sys(&mut door_vuc, &soc_ready(), now), asked(AppMode::VisualOff));

        // Pressing START mid-silent-boot switches the boot target back to UserOn and notifies the
        // host immediately so the early logo lights up before `soc_ready`.
        let mut early_start_vuc = Vuc::new(now);
        assert_eq!(
            early_start_vuc.host_message(
                &HostMessage::Bsi {
                    life_phase: LifePhase::Wakeup,
                    ignition: Ignition::Off,
                    shutdown_media: false,
                    electrical_network: ElectricalNetwork::Normal,
                    radio_toggle: false,
                },
                now,
            ),
            [Action::Host(GuestMessage::Mode(AppMode::VisualOff))]
        );
        assert_eq!(
            early_start_vuc.host_message(&HostMessage::Ignition(Ignition::On), now),
            [Action::Host(GuestMessage::Mode(AppMode::UserOn))]
        );
        assert_eq!(sys(&mut early_start_vuc, &soc_ready(), now), asked(AppMode::UserOn));
    }

    #[test]
    fn clock_only_reaches_a_ready_powered_can_plugin() {
        let now = Instant::now();
        let mut vuc = booted(now);
        let payload = [0x9a, 12, 31, 23, 59, 0, 0, 0];
        let clock = HostMessage::Clock(payload);
        assert!(vuc.host_message(&clock, now).is_empty());
        let ready = wrote_frame(&[0x42, 0, 0, 0, 0, 1]);
        vuc.device_event(VucDevice::Can, &ready, now);
        assert_eq!(vuc.deadline(), None);
        assert_eq!(
            vuc.host_message(&clock, now),
            [Action::SendPeriodic {
                device: VucDevice::Can,
                frame: can::bus_frame(0x276, &payload),
            }]
        );
        vuc.device_event(VucDevice::Can, &wrote_frame(&[0x42, 0x0d]), now);
        assert!(vuc.host_message(&clock, now).is_empty());
        vuc.host_message(&HostMessage::FastShutdown, now);
        sys(&mut vuc, &wrote_frame(&[0xc1, 0x12]), now);
        vuc.device_event(VucDevice::Can, &ready, now);
        assert!(vuc.host_message(&clock, now).is_empty());
    }

    #[test]
    fn mark_operational_emits_once_and_replays_on_host_greeting() {
        let now = Instant::now();
        let mut vuc = booted(now);
        assert_eq!(vuc.mark_operational(), [Action::Host(GuestMessage::Operational)]);
        assert_eq!(vuc.mark_operational(), [], "idempotent");
        assert_eq!(
            vuc.host_message(&HostMessage::Hello { version: VERSION }, now),
            [
                Action::Host(GuestMessage::Hello { version: VERSION }),
                Action::Host(GuestMessage::Mode(AppMode::UserOn)),
                Action::Host(GuestMessage::Operational),
            ]
        );
    }

    #[test]
    fn black_panel_updates_bsi_can_frame_036() {
        let now = Instant::now();
        let mut vuc = booted(now);
        let ready = wrote_frame(&[0x42, 0, 0, 0, 0, 1]);
        vuc.device_event(VucDevice::Can, &ready, now);

        let on = vuc.host_message(&HostMessage::BlackPanel { active: true }, now);
        assert!(vuc.vehicle().black_panel);
        let bsi_on = vuc.vehicle().frames()[0].clone();
        assert_ne!(bsi_on[bsi_on.len() - 5] & 0x10, 0);
        assert!(
            on.iter()
                .any(|action| matches!(action, Action::Send { device: VucDevice::Can, frame } if frame == &bsi_on))
        );

        let off = vuc.host_message(&HostMessage::BlackPanel { active: false }, now);
        assert!(!vuc.vehicle().black_panel);
        let bsi_off = vuc.vehicle().frames()[0].clone();
        assert_eq!(bsi_off[bsi_off.len() - 5] & 0x10, 0);
        assert!(
            off.iter()
                .any(|action| matches!(action, Action::Send { device: VucDevice::Can, frame } if frame == &bsi_off))
        );
    }

    #[test]
    fn microphone_enable_and_capture_state_round_trip() {
        let now = Instant::now();
        let mut vuc = booted(now);
        assert_eq!(
            vuc.host_message(&HostMessage::Microphone { enabled: true }, now),
            [Action::Microphone { enabled: true }]
        );
        assert_eq!(
            vuc.set_mic_capturing(true),
            [Action::Host(GuestMessage::Microphone { capturing: true })]
        );
        assert_eq!(vuc.set_mic_capturing(true), [], "idempotent");
        assert_eq!(
            vuc.host_message(&HostMessage::Hello { version: VERSION }, now),
            [
                Action::Host(GuestMessage::Hello { version: VERSION }),
                Action::Host(GuestMessage::Mode(AppMode::UserOn)),
                Action::Host(GuestMessage::Microphone { capturing: true }),
            ]
        );
        assert_eq!(
            vuc.set_mic_capturing(false),
            [Action::Host(GuestMessage::Microphone { capturing: false })]
        );
    }

    #[test]
    fn host_gone_returns_moving_vehicle_cleanly_to_parked() {
        let now = Instant::now();
        let mut vuc = booted(now);
        let ready = [0x42, 0x00, 0x00, 0x00, 0x00, 0x01];
        vuc.device_event(VucDevice::Can, &wrote_frame(&ready), now);

        // Untouched parked car emits no CAN frames on host_gone.
        assert_eq!(vuc.host_gone(now), [Action::Microphone { enabled: false }]);

        // Moving car emits periodic driving frames, then resets cleanly to parked on host_gone.
        let moving = can::DrivingState {
            speed: 8_000,
            gear: can::Gear::Drive(can::ForwardGear::Fifth),
            handbrake: false,
            odometer: 100_050,
            telemetry: can::DrivingTelemetry {
                rpm: 1_900,
                accel_pedal: 55,
                brake: false,
                steering_decideg: 300,
                wheel_ticks_rl: 500,
                wheel_ticks_rr: 510,
                fuel_level_pct: 65,
                instant_consumption_tenths: Some(52),
                range_km: 500,
                trip1: can::TripReading::default(),
                trip2: can::TripReading::default(),
                stt_secs: 0,
                battery_voltage_dv: can::RUNNING_VOLTAGE_DV,
            },
        };
        let drive_actions = vuc.host_message(&HostMessage::Driving(moving), now);
        assert_eq!(
            drive_actions.first(),
            Some(&Action::send(VucDevice::Can, can::time_sync_frame(CAN_CLOCK_EPOCH_MS))),
            "first driving burst syncs the CAN plug-in clock once"
        );
        assert!(
            drive_actions[1..]
                .iter()
                .all(|a| matches!(a, Action::SendPeriodic { device: VucDevice::Can, .. }))
        );
        assert_eq!(vuc.vehicle().speed, 8_000);

        // Subsequent driving ticks skip redundant time-sync frames and advance the 02 03 timestamp.
        let later = now + Duration::from_millis(100);
        let expected_ts = (CAN_CLOCK_EPOCH_MS + 100).to_be_bytes();
        let second_actions = vuc.host_message(&HostMessage::Driving(moving), later);
        assert!(
            second_actions
                .iter()
                .all(|a| matches!(a, Action::SendPeriodic { device: VucDevice::Can, .. }))
        );
        assert!(second_actions.iter().all(|a| match a {
            Action::SendPeriodic { frame, .. } => !frame.starts_with(&[0x02, 0x0a]),
            _ => false,
        }));
        let ts_frames: Vec<&[u8]> = second_actions
            .iter()
            .filter_map(|a| match a {
                Action::SendPeriodic { frame, .. } if frame.starts_with(&[0x02, 0x03]) => {
                    Some(frame.as_slice())
                }
                _ => None,
            })
            .collect();
        assert_eq!(ts_frames.len(), 2);
        assert!(ts_frames.iter().all(|f| f[2..6] == expected_ts));

        // Mid-drive vehicle updates (e.g. outside temperature) keep 0x0F6 timestamped and omit
        // 0x0E6 so they never inject duplicate unchanged wheel ticks between driving ticks.
        let temp_actions = vuc.host_message(&HostMessage::OutsideTemperature(15), later);
        let temp_ts: Vec<&[u8]> = temp_actions
            .iter()
            .filter_map(|a| match a {
                Action::Send { frame, .. } if frame.starts_with(&[0x02, 0x03]) => {
                    Some(frame.as_slice())
                }
                _ => None,
            })
            .collect();
        assert_eq!(temp_ts.len(), 1);
        assert_eq!(&temp_ts[0][2..6], &expected_ts);
        assert_eq!(u16::from_be_bytes([temp_ts[0][6], temp_ts[0][7]]), can::ID_ENGINE_STATUS);
        assert!(
            !temp_actions.iter().any(|a| match a {
                Action::Send { frame, .. } | Action::SendPeriodic { frame, .. } => {
                    (frame.starts_with(&[0x02, 0x01]) && frame.get(2..4) == Some(&[0x00, 0xe6]))
                        || (frame.starts_with(&[0x02, 0x03])
                            && frame.get(6..8) == Some(&[0x00, 0xe6]))
                }
                _ => false,
            }),
            "outside-temperature update between driving ticks must send no 0x0E6 frame"
        );

        let gone_actions = vuc.host_gone(later);
        assert!(
            gone_actions
                .iter()
                .any(|a| matches!(a, Action::SendPeriodic { device: VucDevice::Can, .. }))
        );
        assert_eq!(vuc.vehicle().speed, 0);
        assert_eq!(vuc.vehicle().gear, can::Gear::Park);
        assert!(vuc.vehicle().handbrake);
        let parked = vuc.vehicle().driving;
        assert_eq!(parked.steering_decideg, 0);
        assert_eq!(parked.accel_pedal, 0);
        assert!(!parked.brake);
        assert_eq!(parked.instant_consumption_tenths, None);
        assert_eq!(parked.rpm, can::PARKED_IDLE_RPM);
        assert_eq!(parked.wheel_ticks_rl, 500, "cumulative wheel ticks preserved");

        // CAN shutdown clears sync state and suppresses driving frames until Ready returns.
        let shutdown = [0x42, 0x0d];
        assert_eq!(
            vuc.device_event(VucDevice::Can, &wrote_frame(&shutdown), later),
            [Action::Host(GuestMessage::CanShutdown)]
        );
        assert!(vuc.host_message(&HostMessage::Driving(moving), later).is_empty());

        // Re-announcing CAN ready resets sync state so the next driving session syncs once again.
        vuc.device_event(VucDevice::Can, &wrote_frame(&ready), later);
        let resync_actions = vuc.host_message(&HostMessage::Driving(moving), later);
        assert_eq!(
            resync_actions.first(),
            Some(&Action::send(VucDevice::Can, can::time_sync_frame(CAN_CLOCK_EPOCH_MS + 100)))
        );
    }

    #[test]
    fn can_time_sync_handles_pre_ready_driving_power_off_and_u32_wrap() {
        let start = Instant::now();
        let mut vuc = Vuc::new(start);
        let moving = can::DrivingState {
            speed: 5_000,
            gear: can::Gear::Drive(can::ForwardGear::Third),
            handbrake: false,
            odometer: 100_010,
            telemetry: can::DrivingTelemetry {
                rpm: 1_800,
                accel_pedal: 40,
                brake: false,
                steering_decideg: 0,
                wheel_ticks_rl: 10,
                wheel_ticks_rr: 10,
                fuel_level_pct: 70,
                instant_consumption_tenths: Some(50),
                range_km: 500,
                trip1: can::TripReading::default(),
                trip2: can::TripReading::default(),
                stt_secs: 0,
                battery_voltage_dv: can::RUNNING_VOLTAGE_DV,
            },
        };

        // Driving before CAN Ready emits nothing and does not mark the session synced.
        assert!(vuc.host_message(&HostMessage::Driving(moving), start).is_empty());

        // u32 wraparound across u32::MAX wraps cleanly without panicking.
        let wrapped_at =
            start + Duration::from_millis(u64::from(u32::MAX - CAN_CLOCK_EPOCH_MS) + 5);
        assert_eq!(vuc.can_timestamp_ms(wrapped_at), 4);

        // Once Ready arrives, the first Driving burst still emits 02 0a.
        let ready = [0x42, 0x00, 0x00, 0x00, 0x00, 0x01];
        vuc.device_event(VucDevice::Can, &wrote_frame(&ready), wrapped_at);
        let synced = vuc.host_message(&HostMessage::Driving(moving), wrapped_at);
        assert_eq!(synced.first(), Some(&Action::send(VucDevice::Can, can::time_sync_frame(4))));

        // After PowerOff, Driving still stores vehicle state (like Climate/Aids) while withholding
        // CAN frames, and host_gone emits neither 02 0a nor 02 03 frames.
        vuc.device_event(VucDevice::Sys, &wrote_frame(&[0xc1, 0x00, 0, 0, 0, 0]), wrapped_at);
        vuc.host_message(&HostMessage::FastShutdown, wrapped_at);
        vuc.device_event(VucDevice::Sys, &wrote_frame(&[0xc1, 0x12, 0x00]), wrapped_at);
        let faster = can::DrivingState { speed: 9_000, ..moving };
        assert!(vuc.host_message(&HostMessage::Driving(faster), wrapped_at).is_empty());
        assert_eq!(vuc.vehicle().speed, 9_000, "driving state stored even while powered off");
        assert_eq!(vuc.host_gone(wrapped_at), [Action::Microphone { enabled: false }]);
        assert_eq!(vuc.vehicle().speed, 0, "host_gone still parks stored state");
    }
}
