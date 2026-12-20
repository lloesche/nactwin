//! The VUC's power state machine.
//!
//! Decides SoC power rails, `/dev/vuc_sys` application modes, Energy Economy Mode pop-ups, and
//! timeout resets purely from the BSI's comfort-CAN signals in [`Vehicle`] (`PHASE_VIE`,
//! `DMD_EXTINCTION_MEDIA`, `CDE_M_A_RADIO` in `0x036`; `ETAT_PRINCIP_SEV` in `0x0F6`;
//! `ETAT_RESEAU_ELEC` in `0x236`) together with the SoC's state lines (`OS_BASE_RUNNING`) and
//! `/dev/vuc_sys` reports (`c1 00` ready, `c1 03` mode reached, `c1 0f` HMI ready, `c1 12` fast
//! shutdown ack).
//!
//! Door switches, central locking, the 30-minute economy countdown, and the BSI after-run sleep
//! delay belong to the car's BSI, not here.
//!
//! [`PowerMachine`] is pure logic with an injected [`Instant`] clock: events and time in,
//! [`PowerOutput`]s out, and a [`deadline`](PowerMachine::deadline) telling the caller when to
//! call [`timer`](PowerMachine::timer) next. It never copies [`Vehicle`] fields and keeps its
//! internal network silence/standby timers separate from received CAN signals, so it never
//! fabricates a CAN signal the BSI did not send.

pub mod economy;

use std::time::{Duration, Instant};

use crate::can::{LifePhase, Vehicle};
use crate::sys::{AppMode, Popup};

pub use self::economy::{ECO_HMI_WAIT_TIMEOUT, Economy, POPUP_DURATION};

/// Wait for `c1 00` (SoC ready) after `OS_BASE_RUNNING`; expiry resets the SoC.
pub const SOC_READY_TIMEOUT: Duration = Duration::from_secs(10);
/// Wait for `c1 03` (`UserOn` / `VisualOff`) acknowledgement; expiry resets the SoC.
pub const MODE_ACK_TIMEOUT: Duration = Duration::from_secs(10);
/// Normal shutdown limit (`01 02 01`); expiry escalates to fast shutdown.
pub const NORMAL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(100);
/// LVDS down completion window during normal shutdown.
pub const LVDS_DOWN_TIMEOUT: Duration = Duration::from_secs(13);
/// Fast shutdown without SPY limit (`01 11`, acknowledged by `c1 12`).
pub const FAST_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(12);
/// Silence timeout after `PHASE_VIE = SwitchToStandby` before entering internal standby.
pub const NTW_SILENCE_TIMEOUT: Duration = Duration::from_secs(15);
/// Shutdown protection watchdog once standby is entered (3 minutes); expiry resets the SoC.
pub const NTW_STANDBY_WATCHDOG: Duration = Duration::from_secs(180);

/// Current phase of [`PowerMachine`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Powered on, waiting for `c1 00` (SoC ready).
    Booting {
        /// Whether `c1 00` enters `UserOn` (`true`) or `VisualOff` (`false`).
        target_on: bool,
        /// Armed once `OS_BASE_RUNNING` arrives; `None` before that or after timeout fired.
        ready_deadline: Option<Instant>,
    },
    /// Sent `01 02 02` (`AppMode::UserOn`), waiting for `c1 03 02`.
    UserOnEntering {
        ack_deadline: Option<Instant>,
        /// Emulator choice: buffer a power-knob toggle or visual-off request until `UserOn` is
        /// reached.
        pending_toggle: bool,
    },
    /// Fully running (`AppMode::UserOn` acknowledged).
    UserOn(Economy),
    /// Sent `01 02 03` (`AppMode::VisualOff`), waiting for `c1 03 03`.
    VisualOffEntering {
        ack_deadline: Option<Instant>,
        /// Emulator choice: buffer a power-knob toggle until `VisualOff` is reached.
        pending_toggle: bool,
    },
    /// Running with screens and audio off (`AppMode::VisualOff` acknowledged).
    VisualOff,
    /// Normal BSI-sleep shutdown (`01 02 01`, 100 s + 13 s LVDS down).
    ShuttingDownNormal { down_deadline: Instant, lvds_deadline: Option<Instant>, soc_ack: bool },
    /// Fast shutdown without SPY (`01 11`, 12 s, ack `c1 12`).
    ShuttingDownFast { deadline: Instant },
    /// SoC shutdown completed (or timed out); power is cut.
    PowerOff,
}

/// An input event delivered to [`PowerMachine::handle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerEvent<'a> {
    /// One or more BSI CAN signals in `Vehicle` changed from `prev` to the current `vehicle`.
    VehicleChanged { prev: &'a Vehicle },
    /// `OPTION_SHUTDOWN_MEDIA_EVO` option updated.
    ShutdownMediaEvo(bool),
    /// SoC state lines reported `OS_BASE_RUNNING` (starts the 10 s ready timeout).
    SocBaseRunning,
    /// SoC lifecycle manager ready (`c1 00 ...`).
    SocReady,
    /// SoC reached an application mode (`c1 03 <mode>`).
    ModeReached(AppMode),
    /// SoC HMI ready to show system pop-ups (`c1 0f 01`).
    HmiReady,
    /// SoC acknowledged fast shutdown without SPY (`c1 12`).
    FastShutdownAck,
    /// Host requests fast shutdown without SPY (`01 11`, e.g. app window closing).
    RequestFastShutdown,
}

/// A command emitted by [`PowerMachine`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerOutput {
    /// Send `01 02 <mode>` on `/dev/vuc_sys` and report `mode <mode>` to the host.
    AskMode(AppMode),
    /// Send `01 11 00` on `/dev/vuc_sys` and report `mode shutdown` to the host.
    FastShutdown,
    /// Send `01 0b <byte>` on `/dev/vuc_sys` and report `popup <name> <open|close>` to the host.
    Popup { popup: Popup, open: bool },
    /// Report `power off` to the host so it cuts power cleanly.
    PowerOff,
    /// Watchdog/timeout reset of the SoC (becomes a log entry under `--watchdog log`).
    Reset { reason: &'static str },
}

/// Internal network state (strictly separate from received BSI CAN `Vehicle::life_phase`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum NtwState {
    #[default]
    Active,
    /// Received `PHASE_VIE = SwitchToStandby`; enters `Standby` after [`NTW_SILENCE_TIMEOUT`].
    SwitchingToStandby { deadline: Instant },
    /// Committed to standby/shutdown (`PHASE_VIE = Standby` or 15 s silence expired); armed with
    /// [`NTW_STANDBY_WATCHDOG`] until power-off.
    Standby { watchdog: Option<Instant> },
}

impl NtwState {
    const fn is_standby(self) -> bool {
        matches!(self, Self::Standby { .. })
    }

    const fn deadline(self) -> Option<Instant> {
        match self {
            Self::Active => None,
            Self::SwitchingToStandby { deadline } => Some(deadline),
            Self::Standby { watchdog } => watchdog,
        }
    }
}

/// Pure VUC power state machine driven by [`Vehicle`] changes, `/dev/vuc_sys` events, and time.
#[derive(Debug)]
pub struct PowerMachine {
    phase: Phase,
    /// `OPTION_SHUTDOWN_MEDIA_EVO` (default `false`: radio off immediately on ignition off).
    shutdown_media_evo: bool,
    /// Whether the SoC has reported `c1 0f 01` (HMI ready for pop-ups).
    hmi_ready: bool,
    /// Internal network timers, separate from received `Vehicle::life_phase`.
    ntw: NtwState,
}

impl Default for PowerMachine {
    fn default() -> Self {
        Self::new(false)
    }
}

impl PowerMachine {
    /// Creates a powered-on VUC (`Booting`, targeting `UserOn` until host BSI signals arrive)
    /// with `OPTION_SHUTDOWN_MEDIA_EVO` set to `shutdown_media_evo`.
    pub const fn new(shutdown_media_evo: bool) -> Self {
        Self {
            phase: Phase::Booting { target_on: true, ready_deadline: None },
            shutdown_media_evo,
            hmi_ready: false,
            ntw: NtwState::Active,
        }
    }

    /// The current power phase.
    pub const fn phase(&self) -> Phase {
        self.phase
    }

    /// The [`AppMode`] currently requested of the head unit, or the pending boot target
    /// (`UserOn` / `VisualOff`) while still in `Booting` (see [`Self::requested_mode`] for host
    /// `hello` greetings).
    pub const fn mode(&self) -> AppMode {
        match self.phase {
            Phase::Booting { target_on, .. } => {
                if target_on {
                    AppMode::UserOn
                } else {
                    AppMode::VisualOff
                }
            }
            Phase::UserOnEntering { .. } | Phase::UserOn(_) => AppMode::UserOn,
            Phase::VisualOffEntering { .. } | Phase::VisualOff => AppMode::VisualOff,
            Phase::ShuttingDownNormal { .. } | Phase::ShuttingDownFast { .. } | Phase::PowerOff => {
                AppMode::Shutdown
            }
        }
    }

    /// The pending boot target while still in `Booting`, or `None` once past `Booting`.
    pub const fn boot_mode(&self) -> Option<AppMode> {
        match self.phase {
            Phase::Booting { .. } => Some(self.mode()),
            _ => None,
        }
    }

    /// The [`AppMode`] to report to a newly greeting host: the active mode once past `Booting`,
    /// or `VisualOff` while still in `Booting` if host BSI signals already selected a silent wake.
    pub const fn requested_mode(&self) -> Option<AppMode> {
        match self.phase {
            Phase::Booting { target_on: true, .. } => None,
            Phase::Booting { target_on: false, .. } => Some(AppMode::VisualOff),
            _ => Some(self.mode()),
        }
    }

    /// The mode frame to send when a new `/dev/vuc_sys` reader opens, once past `Booting`.
    pub fn active_mode_frame(&self) -> Option<Vec<u8>> {
        match self.phase {
            Phase::Booting { .. } | Phase::PowerOff => None,
            Phase::ShuttingDownFast { .. } => Some(crate::sys::fast_shutdown_frame()),
            _ => Some(self.mode().frame()),
        }
    }

    /// Returns `true` when the VUC has asked the unit to shut down or already cut power.
    pub const fn is_shutting_down(&self) -> bool {
        matches!(
            self.phase,
            Phase::ShuttingDownNormal { .. } | Phase::ShuttingDownFast { .. } | Phase::PowerOff
        )
    }

    /// Returns `true` once the VUC has emitted `PowerOff`.
    pub const fn is_powered_off(&self) -> bool {
        matches!(self.phase, Phase::PowerOff)
    }

    /// Active system pop-up, if any.
    pub const fn active_popup(&self) -> Option<Popup> {
        match self.phase {
            Phase::UserOn(eco) => eco.active_popup(),
            _ => None,
        }
    }

    /// Next instant at which [`timer`](Self::timer) needs to be called.
    pub fn deadline(&self) -> Option<Instant> {
        let phase_deadline = match self.phase {
            Phase::VisualOff | Phase::PowerOff => None,
            Phase::Booting { ready_deadline, .. } => ready_deadline,
            Phase::UserOnEntering { ack_deadline, .. }
            | Phase::VisualOffEntering { ack_deadline, .. } => ack_deadline,
            Phase::UserOn(eco) => eco.deadline(),
            Phase::ShuttingDownNormal { down_deadline, lvds_deadline, .. } => {
                [Some(down_deadline), lvds_deadline].into_iter().flatten().min()
            }
            Phase::ShuttingDownFast { deadline } => Some(deadline),
        };
        [phase_deadline, self.ntw.deadline()].into_iter().flatten().min()
    }

    /// Feeds one event into the state machine at `now`, reading BSI CAN signals from `vehicle`.
    pub fn handle(
        &mut self,
        vehicle: &Vehicle,
        event: PowerEvent<'_>,
        now: Instant,
    ) -> Vec<PowerOutput> {
        let mut out = Vec::new();
        match event {
            PowerEvent::VehicleChanged { prev } => {
                self.on_vehicle_changed(prev, vehicle, now, &mut out)
            }
            PowerEvent::ShutdownMediaEvo(enabled) => {
                self.on_shutdown_media_evo(enabled, vehicle, now, &mut out);
            }
            PowerEvent::SocBaseRunning => self.on_soc_base_running(now),
            PowerEvent::SocReady => self.on_soc_ready(vehicle, now, &mut out),
            PowerEvent::ModeReached(mode) => self.on_mode_reached(mode, vehicle, now, &mut out),
            PowerEvent::HmiReady => self.on_hmi_ready(now, &mut out),
            PowerEvent::FastShutdownAck => self.on_fast_shutdown_ack(&mut out),
            PowerEvent::RequestFastShutdown => self.enter_fast_shutdown(now, &mut out),
        }
        out
    }

    /// Advances time to `now`, firing every elapsed timer in causal order.
    pub fn timer(&mut self, now: Instant) -> Vec<PowerOutput> {
        let mut out = Vec::new();

        // 1. 15 s SwitchToStandby silence countdown -> internal standby (without altering CAN).
        if matches!(self.ntw, NtwState::SwitchingToStandby { deadline } if now >= deadline) {
            self.enter_ntw_standby(now, &mut out);
        }

        // 2. Economy HMI-ready wait (30 s) and MODE_ECO pop-up (7 s) while in UserOn.
        if let Phase::UserOn(eco) = &mut self.phase
            && eco.tick(now, &mut out)
        {
            self.enter_visual_off_entering(now, &mut out);
        }

        // 3. Phase-specific deadlines (ready, ack, normal/LVDS/fast shutdown).
        match &mut self.phase {
            Phase::Booting { ready_deadline, .. } if ready_deadline.is_some_and(|at| now >= at) => {
                *ready_deadline = None;
                out.push(PowerOutput::Reset {
                    reason: "the SoC did not report ready within 10 s of base OS start",
                });
            }
            Phase::UserOnEntering { ack_deadline, .. }
            | Phase::VisualOffEntering { ack_deadline, .. }
                if ack_deadline.is_some_and(|at| now >= at) =>
            {
                *ack_deadline = None;
                out.push(PowerOutput::Reset {
                    reason: "the SoC did not acknowledge the mode transition within 10 s",
                });
            }
            Phase::ShuttingDownNormal { down_deadline, lvds_deadline, soc_ack } => {
                let (down_at, lvds_expired, acked) =
                    (*down_deadline, lvds_deadline.is_some_and(|at| now >= at), *soc_ack);
                if lvds_expired {
                    if acked {
                        self.enter_power_off(&mut out);
                    } else {
                        *lvds_deadline = None;
                    }
                }
                if matches!(self.phase, Phase::ShuttingDownNormal { .. }) && now >= down_at {
                    self.enter_fast_shutdown(now, &mut out);
                }
            }
            Phase::ShuttingDownFast { deadline } if now >= *deadline => {
                self.enter_power_off(&mut out);
            }
            _ => {}
        }

        // 4. 180 s standby watchdog safety net resets the SoC if shutdown never completes.
        if let NtwState::Standby { watchdog } = &mut self.ntw
            && watchdog.is_some_and(|at| now >= at)
        {
            *watchdog = None;
            if !matches!(self.phase, Phase::PowerOff) {
                out.push(PowerOutput::Reset {
                    reason: "shutdown did not complete within the 180 s standby watchdog",
                });
            }
        }

        out
    }

    fn on_vehicle_changed(
        &mut self,
        prev: &Vehicle,
        next: &Vehicle,
        now: Instant,
        out: &mut Vec<PowerOutput>,
    ) {
        if prev.life_phase != next.life_phase {
            self.on_life_phase(next, now, out);
        }
        if prev.ignition != next.ignition {
            self.on_ignition(prev.ignition.is_on(), next, now, out);
        }
        if prev.shutdown_media != next.shutdown_media {
            self.on_shutdown_media(prev.shutdown_media, next, now, out);
        }
        if prev.electrical_network != next.electrical_network {
            self.on_electrical_network(prev.electrical_network.is_economy(), next, now, out);
        }
        if prev.radio_toggle != next.radio_toggle {
            self.on_off_toggle(next, now, out);
        }
    }

    fn on_life_phase(&mut self, vehicle: &Vehicle, now: Instant, out: &mut Vec<PowerOutput>) {
        if self.is_shutting_down() || self.ntw.is_standby() {
            return;
        }
        match vehicle.life_phase {
            LifePhase::Normal | LifePhase::ComOff | LifePhase::Wakeup => {
                self.ntw = NtwState::Active;
            }
            LifePhase::SwitchToStandby => {
                self.ntw = NtwState::SwitchingToStandby { deadline: now + NTW_SILENCE_TIMEOUT };
            }
            LifePhase::Standby => {
                self.enter_ntw_standby(now, out);
                return;
            }
        }

        let awake_for_boot = self.is_awake_for_boot(vehicle);
        match self.phase {
            Phase::Booting { ref mut target_on, .. } => match vehicle.life_phase {
                LifePhase::SwitchToStandby => *target_on = false,
                _ if vehicle.is_ignition_on() && awake_for_boot => *target_on = true,
                _ => {}
            },
            Phase::UserOn(_) if vehicle.life_phase == LifePhase::SwitchToStandby => {
                self.enter_visual_off_entering(now, out);
            }
            Phase::VisualOff if self.can_auto_wake(vehicle) => {
                self.enter_user_on_entering(now, out);
            }
            _ => {}
        }
    }

    /// Transitions internal network state to standby without modifying received `Vehicle`.
    fn enter_ntw_standby(&mut self, now: Instant, out: &mut Vec<PowerOutput>) {
        if !self.ntw.is_standby() {
            let watchdog =
                (!matches!(self.phase, Phase::PowerOff)).then(|| now + NTW_STANDBY_WATCHDOG);
            self.ntw = NtwState::Standby { watchdog };
        }
        match self.phase {
            // Wait while booting rather than cutting power mid-boot; `on_soc_ready` starts
            // normal shutdown once `c1 00` arrives.
            Phase::Booting { ref mut target_on, .. } => *target_on = false,
            Phase::UserOn(_) | Phase::VisualOff => self.enter_normal_shutdown(now, out),
            Phase::UserOnEntering { .. }
            | Phase::VisualOffEntering { .. }
            | Phase::ShuttingDownNormal { .. }
            | Phase::ShuttingDownFast { .. }
            | Phase::PowerOff => {}
        }
    }

    fn on_ignition(
        &mut self,
        was_on: bool,
        vehicle: &Vehicle,
        now: Instant,
        out: &mut Vec<PowerOutput>,
    ) {
        let now_on = vehicle.is_ignition_on();
        let awake_for_boot = self.is_awake_for_boot(vehicle);

        let should_voff = self.should_visual_off(vehicle);
        match self.phase {
            Phase::Booting { ref mut target_on, .. } => {
                // Booting with ignition off targets VisualOff (regardless of
                // OPTION_SHUTDOWN_MEDIA_EVO) unless toggled. Guarding on `was_on` avoids
                // clobbering a toggle on a non-falling transition.
                if now_on && awake_for_boot {
                    *target_on = true;
                } else if was_on && !now_on {
                    *target_on = false;
                }
            }
            Phase::UserOnEntering { ref mut pending_toggle, .. } => {
                // Emulator choice: buffer falling ignition edge until `UserOn` is reached.
                if !now_on && was_on && should_voff {
                    *pending_toggle = true;
                } else if now_on {
                    *pending_toggle = false;
                }
            }
            Phase::UserOn(_) if was_on && !now_on => {
                self.enter_visual_off_if_permitted(vehicle, now, out);
            }
            Phase::VisualOff if self.can_auto_wake(vehicle) => {
                self.enter_user_on_entering(now, out);
            }
            _ => {}
        }
    }

    fn on_shutdown_media(
        &mut self,
        was_active: bool,
        vehicle: &Vehicle,
        now: Instant,
        out: &mut Vec<PowerOutput>,
    ) {
        let rising = !was_active && vehicle.shutdown_media;
        if !rising || !self.shutdown_media_evo || vehicle.is_ignition_on() {
            return;
        }
        self.trigger_visual_off_request(vehicle, now, out);
    }

    fn on_shutdown_media_evo(
        &mut self,
        enabled: bool,
        vehicle: &Vehicle,
        now: Instant,
        out: &mut Vec<PowerOutput>,
    ) {
        let was_enabled = self.shutdown_media_evo;
        self.shutdown_media_evo = enabled;
        if !was_enabled || enabled || !self.should_visual_off(vehicle) {
            return;
        }
        self.trigger_visual_off_request(vehicle, now, out);
    }

    fn trigger_visual_off_request(
        &mut self,
        vehicle: &Vehicle,
        now: Instant,
        out: &mut Vec<PowerOutput>,
    ) {
        match self.phase {
            Phase::Booting { ref mut target_on, .. } => *target_on = false,
            Phase::UserOnEntering { ref mut pending_toggle, .. } => *pending_toggle = true,
            Phase::UserOn(_) => self.enter_visual_off_if_permitted(vehicle, now, out),
            _ => {}
        }
    }

    fn on_electrical_network(
        &mut self,
        was_eco: bool,
        vehicle: &Vehicle,
        now: Instant,
        out: &mut Vec<PowerOutput>,
    ) {
        let now_eco = vehicle.electrical_network.is_economy();
        let hmi_ready = self.hmi_ready;
        let can_wake = self.can_auto_wake(vehicle);
        match &mut self.phase {
            Phase::UserOn(eco) => {
                if now_eco {
                    eco.begin(hmi_ready, now, out);
                } else if was_eco {
                    eco.cancel(out);
                }
            }
            Phase::VisualOff if !now_eco && was_eco && can_wake => {
                self.enter_user_on_entering(now, out);
            }
            _ => {}
        }
    }

    fn on_off_toggle(&mut self, vehicle: &Vehicle, now: Instant, out: &mut Vec<PowerOutput>) {
        let active_net = self.is_network_active(vehicle);
        match self.phase {
            Phase::Booting { ref mut target_on, .. } => {
                if !vehicle.is_ignition_on()
                    && !self.ntw.is_standby()
                    && vehicle.life_phase != LifePhase::SwitchToStandby
                {
                    *target_on = !*target_on;
                }
            }
            Phase::UserOnEntering { ref mut pending_toggle, .. } if !vehicle.is_ignition_on() => {
                // Emulator choice: toggle a buffered power-knob press arriving mid-transition.
                *pending_toggle = !*pending_toggle;
            }
            Phase::UserOn(_) if !vehicle.is_ignition_on() => {
                self.enter_visual_off_entering(now, out);
            }
            Phase::VisualOffEntering { ref mut pending_toggle, .. } => {
                // Emulator choice: toggle a buffered power-knob press arriving mid-transition.
                if active_net {
                    *pending_toggle = !*pending_toggle;
                }
            }
            Phase::VisualOff if active_net => {
                self.enter_user_on_entering(now, out);
            }
            _ => {}
        }
    }

    fn on_soc_base_running(&mut self, now: Instant) {
        if let Phase::Booting { ref mut ready_deadline, .. } = self.phase
            && ready_deadline.is_none()
        {
            *ready_deadline = Some(now + SOC_READY_TIMEOUT);
        }
    }

    fn on_soc_ready(&mut self, vehicle: &Vehicle, now: Instant, out: &mut Vec<PowerOutput>) {
        let Phase::Booting { target_on, .. } = self.phase else {
            return;
        };
        if self.ntw.is_standby() {
            self.enter_normal_shutdown(now, out);
        } else if target_on && self.is_awake_for_boot(vehicle) {
            self.enter_user_on_entering(now, out);
        } else {
            self.enter_visual_off_entering(now, out);
        }
    }

    fn on_mode_reached(
        &mut self,
        mode: AppMode,
        vehicle: &Vehicle,
        now: Instant,
        out: &mut Vec<PowerOutput>,
    ) {
        match (self.phase, mode) {
            (Phase::UserOnEntering { pending_toggle, .. }, AppMode::UserOn) => {
                self.enter_user_on(pending_toggle, vehicle, now, out);
            }
            (Phase::VisualOffEntering { pending_toggle, .. }, AppMode::VisualOff) => {
                self.enter_visual_off(pending_toggle, vehicle, now, out);
            }
            (Phase::ShuttingDownNormal { down_deadline, lvds_deadline, .. }, AppMode::Shutdown) => {
                if lvds_deadline.is_none_or(|at| now >= at) {
                    self.enter_power_off(out);
                } else {
                    self.phase =
                        Phase::ShuttingDownNormal { down_deadline, lvds_deadline, soc_ack: true };
                }
            }
            (Phase::ShuttingDownFast { .. }, AppMode::Shutdown) => {
                self.enter_power_off(out);
            }
            _ => {}
        }
    }

    fn on_hmi_ready(&mut self, now: Instant, out: &mut Vec<PowerOutput>) {
        self.hmi_ready = true;
        if let Phase::UserOn(eco) = &mut self.phase {
            eco.on_hmi_ready(now, out);
        }
    }

    fn on_fast_shutdown_ack(&mut self, out: &mut Vec<PowerOutput>) {
        if matches!(self.phase, Phase::ShuttingDownFast { .. }) {
            self.enter_power_off(out);
        }
    }

    const fn is_network_active(&self, vehicle: &Vehicle) -> bool {
        !self.ntw.is_standby() && vehicle.life_phase.is_active()
    }

    const fn is_awake_for_boot(&self, vehicle: &Vehicle) -> bool {
        self.is_network_active(vehicle)
            || (!self.ntw.is_standby() && matches!(vehicle.life_phase, LifePhase::Wakeup))
    }

    const fn can_auto_wake(&self, vehicle: &Vehicle) -> bool {
        self.is_network_active(vehicle)
            && vehicle.is_ignition_on()
            && !vehicle.electrical_network.is_economy()
    }

    const fn should_visual_off(&self, vehicle: &Vehicle) -> bool {
        !vehicle.is_ignition_on() && (!self.shutdown_media_evo || vehicle.shutdown_media)
    }

    fn enter_visual_off_if_permitted(
        &mut self,
        vehicle: &Vehicle,
        now: Instant,
        out: &mut Vec<PowerOutput>,
    ) {
        if self.should_visual_off(vehicle) && !vehicle.electrical_network.is_economy() {
            self.enter_visual_off_entering(now, out);
        }
    }

    /// Transitions `self.phase` to `next`, closing any open `MODE_ECO` pop-up on leaving `UserOn`.
    fn set_phase(&mut self, next: Phase, out: &mut Vec<PowerOutput>) {
        if !matches!(next, Phase::UserOn(_))
            && let Phase::UserOn(eco) = &mut self.phase
        {
            eco.cancel(out);
        }
        self.phase = next;
    }

    fn enter_user_on_entering(&mut self, now: Instant, out: &mut Vec<PowerOutput>) {
        self.set_phase(
            Phase::UserOnEntering {
                ack_deadline: Some(now + MODE_ACK_TIMEOUT),
                pending_toggle: false,
            },
            out,
        );
        out.push(PowerOutput::AskMode(AppMode::UserOn));
    }

    fn enter_user_on(
        &mut self,
        pending_toggle: bool,
        vehicle: &Vehicle,
        now: Instant,
        out: &mut Vec<PowerOutput>,
    ) {
        if self.ntw.is_standby() {
            self.enter_normal_shutdown(now, out);
        } else if vehicle.life_phase == LifePhase::SwitchToStandby {
            self.enter_visual_off_entering(now, out);
        } else {
            let mut eco = Economy::default();
            if vehicle.electrical_network.is_economy() {
                eco.begin(self.hmi_ready, now, out);
                self.set_phase(Phase::UserOn(eco), out);
            } else {
                self.set_phase(Phase::UserOn(eco), out);
                if pending_toggle && !vehicle.is_ignition_on() {
                    self.enter_visual_off_entering(now, out);
                }
            }
        }
    }

    fn enter_visual_off_entering(&mut self, now: Instant, out: &mut Vec<PowerOutput>) {
        self.set_phase(
            Phase::VisualOffEntering {
                ack_deadline: Some(now + MODE_ACK_TIMEOUT),
                pending_toggle: false,
            },
            out,
        );
        out.push(PowerOutput::AskMode(AppMode::VisualOff));
    }

    fn enter_visual_off(
        &mut self,
        pending_toggle: bool,
        vehicle: &Vehicle,
        now: Instant,
        out: &mut Vec<PowerOutput>,
    ) {
        self.set_phase(Phase::VisualOff, out);
        if self.ntw.is_standby() {
            self.enter_normal_shutdown(now, out);
        } else if (self.is_network_active(vehicle) && pending_toggle) || self.can_auto_wake(vehicle)
        {
            self.enter_user_on_entering(now, out);
        }
    }

    fn enter_normal_shutdown(&mut self, now: Instant, out: &mut Vec<PowerOutput>) {
        if self.is_shutting_down() {
            return;
        }
        self.set_phase(
            Phase::ShuttingDownNormal {
                down_deadline: now + NORMAL_SHUTDOWN_TIMEOUT,
                lvds_deadline: Some(now + LVDS_DOWN_TIMEOUT),
                soc_ack: false,
            },
            out,
        );
        out.push(PowerOutput::AskMode(AppMode::Shutdown));
    }

    fn enter_fast_shutdown(&mut self, now: Instant, out: &mut Vec<PowerOutput>) {
        match self.phase {
            Phase::PowerOff | Phase::ShuttingDownFast { .. } => return,
            // Already acknowledged normal shutdown (`c1 03 01`) and only waiting out the 13 s
            // LVDS window: power off immediately instead of asking a stopped SoC for `01 11`.
            Phase::ShuttingDownNormal { soc_ack: true, .. } => {
                self.enter_power_off(out);
                return;
            }
            _ => {}
        }
        self.set_phase(Phase::ShuttingDownFast { deadline: now + FAST_SHUTDOWN_TIMEOUT }, out);
        out.push(PowerOutput::FastShutdown);
    }

    fn enter_power_off(&mut self, out: &mut Vec<PowerOutput>) {
        self.ntw = NtwState::Standby { watchdog: None };
        if matches!(self.phase, Phase::PowerOff) {
            return;
        }
        self.set_phase(Phase::PowerOff, out);
        out.push(PowerOutput::PowerOff);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::can::{ElectricalNetwork, Ignition};

    struct Rig {
        pm: PowerMachine,
        vehicle: Vehicle,
    }

    impl Rig {
        fn new(shutdown_media_evo: bool) -> Self {
            Self { pm: PowerMachine::new(shutdown_media_evo), vehicle: Vehicle::default() }
        }

        fn booted(t0: Instant, shutdown_media_evo: bool) -> Self {
            let mut rig = Self::new(shutdown_media_evo);
            assert!(matches!(rig.pm.phase(), Phase::Booting { target_on: true, .. }));
            assert_eq!(
                rig.event(PowerEvent::SocReady, t0),
                [PowerOutput::AskMode(AppMode::UserOn)]
            );
            assert!(matches!(rig.pm.phase(), Phase::UserOnEntering { .. }));
            assert_eq!(rig.event(PowerEvent::ModeReached(AppMode::UserOn), t0), []);
            assert!(matches!(rig.pm.phase(), Phase::UserOn(_)));
            rig
        }

        fn event(&mut self, event: PowerEvent<'_>, now: Instant) -> Vec<PowerOutput> {
            self.pm.handle(&self.vehicle, event, now)
        }

        fn update(&mut self, now: Instant, f: impl FnOnce(&mut Vehicle)) -> Vec<PowerOutput> {
            let prev = self.vehicle;
            f(&mut self.vehicle);
            self.pm.handle(&self.vehicle, PowerEvent::VehicleChanged { prev: &prev }, now)
        }
    }

    #[test]
    fn booting_with_ignition_off_targets_visual_off_unless_toggled() {
        let t0 = Instant::now();
        for (toggle, expected) in [(false, AppMode::VisualOff), (true, AppMode::UserOn)] {
            let mut rig = Rig::new(false);
            rig.update(t0, |v| {
                v.life_phase = LifePhase::Wakeup;
                v.ignition = Ignition::Off;
            });
            rig.update(t0, |v| v.life_phase = LifePhase::Normal);
            assert!(matches!(rig.pm.phase(), Phase::Booting { target_on: false, .. }));
            if toggle {
                rig.update(t0, |v| v.radio_toggle = !v.radio_toggle);
                assert!(matches!(rig.pm.phase(), Phase::Booting { target_on: true, .. }));
            }
            assert_eq!(rig.event(PowerEvent::SocReady, t0), [PowerOutput::AskMode(expected)]);
        }
    }

    #[test]
    fn soc_ready_and_mode_ack_and_standby_watchdog_timeouts_trigger_reset() {
        let t0 = Instant::now();

        let mut rig = Rig::new(false);
        assert_eq!(rig.pm.deadline(), None);
        rig.event(PowerEvent::SocBaseRunning, t0);
        assert_eq!(rig.pm.deadline(), Some(t0 + SOC_READY_TIMEOUT));
        assert!(matches!(
            rig.pm.timer(t0 + SOC_READY_TIMEOUT).as_slice(),
            [PowerOutput::Reset { .. }]
        ));
        // Under --watchdog log, a late SocReady still transitions cleanly.
        let t1 = t0 + SOC_READY_TIMEOUT + Duration::from_secs(1);
        assert_eq!(rig.event(PowerEvent::SocReady, t1), [PowerOutput::AskMode(AppMode::UserOn)]);
        assert_eq!(rig.pm.deadline(), Some(t1 + MODE_ACK_TIMEOUT));
        assert!(matches!(
            rig.pm.timer(t1 + MODE_ACK_TIMEOUT).as_slice(),
            [PowerOutput::Reset { .. }]
        ));
        assert!(matches!(rig.pm.phase(), Phase::UserOnEntering { .. }));

        // 180 s standby watchdog resets if shutdown never finishes.
        let mut rig2 = Rig::new(false);
        rig2.event(PowerEvent::SocReady, t0);
        rig2.update(t0, |v| v.life_phase = LifePhase::Standby);
        assert!(matches!(
            rig2.pm.timer(t0 + MODE_ACK_TIMEOUT).as_slice(),
            [PowerOutput::Reset { .. }]
        ));
        assert!(matches!(
            rig2.pm.timer(t0 + NTW_STANDBY_WATCHDOG).as_slice(),
            [PowerOutput::Reset { .. }]
        ));
    }

    #[test]
    fn ignition_off_with_default_option_enters_visual_off_immediately() {
        let t0 = Instant::now();
        let mut rig = Rig::booted(t0, false);
        assert_eq!(
            rig.update(t0, |v| v.ignition = Ignition::Off),
            [PowerOutput::AskMode(AppMode::VisualOff)]
        );
        assert!(matches!(rig.pm.phase(), Phase::VisualOffEntering { .. }));
        assert_eq!(rig.event(PowerEvent::ModeReached(AppMode::VisualOff), t0), []);
        assert_eq!(rig.pm.phase(), Phase::VisualOff);

        assert_eq!(
            rig.update(t0, |v| v.ignition = Ignition::On),
            [PowerOutput::AskMode(AppMode::UserOn)]
        );
        assert_eq!(rig.event(PowerEvent::ModeReached(AppMode::UserOn), t0), []);
        assert!(matches!(rig.pm.phase(), Phase::UserOn(_)));
    }

    #[test]
    fn ignition_off_with_shutdown_media_evo_waits_for_dmd_extinction_media_rising_edge() {
        let t0 = Instant::now();
        let mut rig = Rig::booted(t0, true);

        assert!(rig.update(t0, |v| v.ignition = Ignition::Off).is_empty());
        assert!(matches!(rig.pm.phase(), Phase::UserOn(_)));

        assert_eq!(
            rig.update(t0, |v| v.shutdown_media = true),
            [PowerOutput::AskMode(AppMode::VisualOff)]
        );
        rig.event(PowerEvent::ModeReached(AppMode::VisualOff), t0);
        assert_eq!(rig.pm.phase(), Phase::VisualOff);

        // While ignition is ON, DMD_EXTINCTION_MEDIA rising edge is ignored.
        rig.update(t0, |v| v.ignition = Ignition::On);
        rig.event(PowerEvent::ModeReached(AppMode::UserOn), t0);
        rig.update(t0, |v| v.shutdown_media = false);
        assert!(rig.update(t0, |v| v.shutdown_media = true).is_empty());
        assert!(matches!(rig.pm.phase(), Phase::UserOn(_)));

        // If DMD_EXTINCTION_MEDIA is already 1 when ignition turns off, enter VisualOff at once.
        assert_eq!(
            rig.update(t0, |v| v.ignition = Ignition::Off),
            [PowerOutput::AskMode(AppMode::VisualOff)]
        );
    }

    #[test]
    fn radio_toggle_wakes_and_sleeps_only_when_ignition_is_off() {
        let t0 = Instant::now();
        let mut rig = Rig::booted(t0, false);

        assert!(rig.update(t0, |v| v.radio_toggle = !v.radio_toggle).is_empty());
        assert!(matches!(rig.pm.phase(), Phase::UserOn(_)));

        rig.update(t0, |v| v.ignition = Ignition::Off);
        rig.event(PowerEvent::ModeReached(AppMode::VisualOff), t0);
        assert_eq!(
            rig.update(t0, |v| v.radio_toggle = !v.radio_toggle),
            [PowerOutput::AskMode(AppMode::UserOn)]
        );
        rig.event(PowerEvent::ModeReached(AppMode::UserOn), t0);
        assert_eq!(
            rig.update(t0, |v| v.radio_toggle = !v.radio_toggle),
            [PowerOutput::AskMode(AppMode::VisualOff)]
        );
    }

    #[test]
    fn economy_mode_waits_for_hmi_ready_shows_mode_eco_for_seven_seconds_and_blocks_bypass() {
        let t0 = Instant::now();
        let mut rig = Rig::booted(t0, false);

        assert!(rig.update(t0, |v| v.electrical_network = ElectricalNetwork::Economy).is_empty());
        assert_eq!(rig.pm.deadline(), Some(t0 + ECO_HMI_WAIT_TIMEOUT));

        let t1 = t0 + Duration::from_secs(3);
        assert_eq!(
            rig.event(PowerEvent::HmiReady, t1),
            [PowerOutput::Popup { popup: Popup::ModeEco, open: true }]
        );
        assert_eq!(rig.pm.active_popup(), Some(Popup::ModeEco));
        assert_eq!(rig.pm.deadline(), Some(t1 + POPUP_DURATION));

        let t2 = t1 + POPUP_DURATION;
        assert_eq!(
            rig.pm.timer(t2),
            [
                PowerOutput::Popup { popup: Popup::ModeEco, open: false },
                PowerOutput::AskMode(AppMode::VisualOff),
            ]
        );
        rig.event(PowerEvent::ModeReached(AppMode::VisualOff), t2);
        assert_eq!(rig.pm.phase(), Phase::VisualOff);

        // Pressing power knob during economy mode briefly enters UserOn, shows MODE_ECO for 7 s,
        // and returns to VisualOff (no manual bypass).
        let t3 = t2 + Duration::from_secs(2);
        assert_eq!(
            rig.update(t3, |v| v.radio_toggle = !v.radio_toggle),
            [PowerOutput::AskMode(AppMode::UserOn)]
        );
        assert_eq!(
            rig.event(PowerEvent::ModeReached(AppMode::UserOn), t3),
            [PowerOutput::Popup { popup: Popup::ModeEco, open: true }]
        );
        assert_eq!(
            rig.pm.timer(t3 + POPUP_DURATION),
            [
                PowerOutput::Popup { popup: Popup::ModeEco, open: false },
                PowerOutput::AskMode(AppMode::VisualOff),
            ]
        );
    }

    #[test]
    fn economy_mode_hmi_wait_falls_back_after_thirty_seconds_and_cancels_on_eco_off() {
        let t0 = Instant::now();
        let mut rig = Rig::booted(t0, false);
        rig.update(t0, |v| v.electrical_network = ElectricalNetwork::Economy);
        let t1 = t0 + ECO_HMI_WAIT_TIMEOUT;
        assert_eq!(rig.pm.timer(t1), [PowerOutput::Popup { popup: Popup::ModeEco, open: true }]);
        assert_eq!(
            rig.update(t1 + Duration::from_secs(2), |v| {
                v.electrical_network = ElectricalNetwork::Normal;
            }),
            [PowerOutput::Popup { popup: Popup::ModeEco, open: false }]
        );
        assert!(matches!(rig.pm.phase(), Phase::UserOn(_)));
        assert_eq!(rig.pm.deadline(), None);
    }

    #[test]
    fn normal_shutdown_waits_for_soc_ack_lvds_window_and_escalates() {
        let t0 = Instant::now();
        let mut rig = Rig::booted(t0, false);
        rig.update(t0, |v| v.ignition = Ignition::Off);
        rig.event(PowerEvent::ModeReached(AppMode::VisualOff), t0);

        assert_eq!(
            rig.update(t0, |v| v.life_phase = LifePhase::Standby),
            [PowerOutput::AskMode(AppMode::Shutdown)]
        );
        assert!(matches!(rig.pm.phase(), Phase::ShuttingDownNormal { .. }));

        assert!(
            rig.event(PowerEvent::ModeReached(AppMode::Shutdown), t0 + Duration::from_secs(5))
                .is_empty()
        );
        assert_eq!(rig.pm.timer(t0 + LVDS_DOWN_TIMEOUT), [PowerOutput::PowerOff]);
        assert_eq!(rig.pm.phase(), Phase::PowerOff);

        // Unacknowledged normal shutdown escalates to FastShutdown at 100 s, then PowerOff at +12 s.
        let mut rig2 = Rig::booted(t0, false);
        rig2.update(t0, |v| v.life_phase = LifePhase::Standby);
        assert!(rig2.pm.timer(t0 + LVDS_DOWN_TIMEOUT).is_empty());
        assert_eq!(rig2.pm.timer(t0 + NORMAL_SHUTDOWN_TIMEOUT), [PowerOutput::FastShutdown]);
        assert!(matches!(rig2.pm.phase(), Phase::ShuttingDownFast { .. }));
        assert_eq!(
            rig2.pm.timer(t0 + NORMAL_SHUTDOWN_TIMEOUT + FAST_SHUTDOWN_TIMEOUT),
            [PowerOutput::PowerOff]
        );
        assert_eq!(rig2.pm.phase(), Phase::PowerOff);
    }

    #[test]
    fn fast_shutdown_respects_ack_and_timeout() {
        let t0 = Instant::now();
        let mut rig = Rig::booted(t0, false);
        assert_eq!(rig.event(PowerEvent::RequestFastShutdown, t0), [PowerOutput::FastShutdown]);
        assert_eq!(rig.pm.deadline(), Some(t0 + FAST_SHUTDOWN_TIMEOUT));
        assert_eq!(
            rig.event(PowerEvent::FastShutdownAck, t0 + Duration::from_secs(2)),
            [PowerOutput::PowerOff]
        );
        assert_eq!(rig.pm.phase(), Phase::PowerOff);

        let mut rig2 = Rig::booted(t0, false);
        rig2.event(PowerEvent::RequestFastShutdown, t0);
        assert_eq!(rig2.pm.timer(t0 + FAST_SHUTDOWN_TIMEOUT), [PowerOutput::PowerOff]);
    }

    #[test]
    fn switch_to_standby_silence_triggers_shutdown_without_fabricating_phase() {
        let t0 = Instant::now();
        let mut rig = Rig::booted(t0, false);
        assert_eq!(
            rig.update(t0, |v| v.life_phase = LifePhase::SwitchToStandby),
            [PowerOutput::AskMode(AppMode::VisualOff)]
        );
        rig.event(PowerEvent::ModeReached(AppMode::VisualOff), t0);
        assert_eq!(
            rig.pm.timer(t0 + NTW_SILENCE_TIMEOUT),
            [PowerOutput::AskMode(AppMode::Shutdown)]
        );
        assert_eq!(rig.vehicle.life_phase, LifePhase::SwitchToStandby);
    }

    #[test]
    fn standby_during_booting_commits_to_shutdown_even_if_wakeup_arrives() {
        let t0 = Instant::now();
        let mut rig = Rig::new(false);
        assert!(rig.update(t0, |v| v.life_phase = LifePhase::Standby).is_empty());
        assert!(matches!(rig.pm.phase(), Phase::Booting { target_on: false, .. }));
        assert!(rig.update(t0, |v| v.life_phase = LifePhase::Wakeup).is_empty());
        assert!(rig.update(t0, |v| v.ignition = Ignition::On).is_empty());
        assert!(rig.update(t0, |v| v.radio_toggle = !v.radio_toggle).is_empty());
        assert_eq!(rig.event(PowerEvent::SocReady, t0), [PowerOutput::AskMode(AppMode::Shutdown)]);
        assert!(matches!(rig.pm.phase(), Phase::ShuttingDownNormal { .. }));
    }

    #[test]
    fn mid_transition_events_and_option_toggle_are_handled_cleanly() {
        let t0 = Instant::now();

        let mut rig = Rig::new(false);
        rig.event(PowerEvent::SocReady, t0);
        assert!(rig.update(t0, |v| v.ignition = Ignition::Off).is_empty());
        assert_eq!(
            rig.event(PowerEvent::ModeReached(AppMode::UserOn), t0),
            [PowerOutput::AskMode(AppMode::VisualOff)]
        );

        assert!(rig.update(t0, |v| v.radio_toggle = !v.radio_toggle).is_empty());
        assert_eq!(
            rig.event(PowerEvent::ModeReached(AppMode::VisualOff), t0),
            [PowerOutput::AskMode(AppMode::UserOn)]
        );

        // Disabling OPTION_SHUTDOWN_MEDIA_EVO while ignition is off triggers VisualOff.
        let mut rig_opt = Rig::booted(t0, true);
        assert!(rig_opt.update(t0, |v| v.ignition = Ignition::Off).is_empty());
        assert_eq!(
            rig_opt.event(PowerEvent::ShutdownMediaEvo(false), t0),
            [PowerOutput::AskMode(AppMode::VisualOff)]
        );

        // Redundant ShutdownMediaEvo(false) must not kick a knob-woken UserOn back to VisualOff.
        let mut rig_knob = Rig::booted(t0, false);
        rig_knob.update(t0, |v| v.ignition = Ignition::Off);
        rig_knob.event(PowerEvent::ModeReached(AppMode::VisualOff), t0);
        rig_knob.update(t0, |v| v.radio_toggle = !v.radio_toggle);
        rig_knob.event(PowerEvent::ModeReached(AppMode::UserOn), t0);
        assert!(rig_knob.event(PowerEvent::ShutdownMediaEvo(false), t0).is_empty());
        assert!(matches!(rig_knob.pm.phase(), Phase::UserOn(_)));

        // Fast knob wake during the 1 s Wakeup pulse still boots directly into UserOn.
        let mut rig_fast = Rig::new(false);
        rig_fast.update(t0, |v| {
            v.life_phase = LifePhase::Wakeup;
            v.ignition = Ignition::Off;
            v.radio_toggle = true;
        });
        assert_eq!(
            rig_fast.event(PowerEvent::SocReady, t0),
            [PowerOutput::AskMode(AppMode::UserOn)]
        );
    }

    #[test]
    fn fast_shutdown_after_normal_soc_ack_powers_off_immediately() {
        let t0 = Instant::now();
        let mut rig = Rig::booted(t0, false);
        assert_eq!(
            rig.update(t0, |v| v.life_phase = LifePhase::Standby),
            [PowerOutput::AskMode(AppMode::Shutdown)]
        );
        assert!(
            rig.event(PowerEvent::ModeReached(AppMode::Shutdown), t0 + Duration::from_secs(2))
                .is_empty()
        );
        assert_eq!(
            rig.event(PowerEvent::RequestFastShutdown, t0 + Duration::from_secs(3)),
            [PowerOutput::PowerOff]
        );
        assert_eq!(rig.pm.phase(), Phase::PowerOff);
    }

    #[test]
    fn mid_transition_radio_toggles_handle_late_sync_double_press_and_forced_visual_off() {
        let t0 = Instant::now();

        // Double knob press during VisualOffEntering cancels out back to VisualOff.
        let mut rig_dbl = Rig::booted(t0, false);
        rig_dbl.update(t0, |v| v.ignition = Ignition::Off);
        assert!(rig_dbl.update(t0, |v| v.radio_toggle = !v.radio_toggle).is_empty());
        assert!(rig_dbl.update(t0, |v| v.radio_toggle = !v.radio_toggle).is_empty());
        assert!(rig_dbl.event(PowerEvent::ModeReached(AppMode::VisualOff), t0).is_empty());
        assert_eq!(rig_dbl.pm.phase(), Phase::VisualOff);

        // Late VUC sync after SocReady (already in UserOnEntering): Ignition(Off) followed by
        // RadioToggle(true) cancels pending_toggle so a parked knob wake stays in UserOn.
        let mut rig_late = Rig::new(false);
        rig_late.event(PowerEvent::SocReady, t0);
        rig_late.update(t0, |v| v.life_phase = LifePhase::Wakeup);
        rig_late.update(t0, |v| v.ignition = Ignition::Off);
        rig_late.update(t0, |v| v.radio_toggle = true);
        assert!(rig_late.event(PowerEvent::ModeReached(AppMode::UserOn), t0).is_empty());
        assert!(matches!(rig_late.pm.phase(), Phase::UserOn(_)));

        // Manual knob press during UserOnEntering with OPTION_SHUTDOWN_MEDIA_EVO enabled forces
        // VisualOff upon reaching UserOn.
        let mut rig_forced = Rig::booted(t0, true);
        rig_forced.update(t0, |v| v.ignition = Ignition::Off);
        rig_forced.update(t0, |v| v.radio_toggle = !v.radio_toggle);
        rig_forced.event(PowerEvent::ModeReached(AppMode::VisualOff), t0);
        rig_forced.update(t0, |v| v.radio_toggle = !v.radio_toggle);
        assert!(matches!(rig_forced.pm.phase(), Phase::UserOnEntering { .. }));
        rig_forced.update(t0, |v| v.radio_toggle = !v.radio_toggle);
        assert_eq!(
            rig_forced.event(PowerEvent::ModeReached(AppMode::UserOn), t0),
            [PowerOutput::AskMode(AppMode::VisualOff)]
        );
    }
}
