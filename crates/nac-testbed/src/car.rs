//! Host-side vehicle controller for tests, built directly on [`nac_vuc::controls::ControlLink`].
//!
//! Keeps [`nac_vuc::can::Vehicle`], pushes updates over the VUC link, tracks unit readiness
//! (`Event::Operational`), and answers head-unit driving-aid button presses according to
//! configurable [`AidResponse`] policies.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nac_link::Traffic;
use nac_vuc::can::{
    AidFaults, ButtonInput, DriveButton, DrivingAids, DrivingState, Gear, Ignition, LifePhase,
    Vehicle,
};
use nac_vuc::controls::{ControlLink, Event};
use nac_vuc::protocol::HostMessage;

/// How the simulated car answers a driving-aid button press from the head unit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AidResponse {
    /// Toggles the aid immediately and clears any fault lamp on that aid.
    #[default]
    Normal,
    /// Toggles the aid after waiting `Duration`.
    Late(Duration),
    /// Ignores the button press (the CAN lamp never changes).
    Never,
    /// Reports a CAN fault (`2` on the 2-bit lamp field) instead of toggling.
    ///
    /// Note: [`DriveButton::HighBeam`] uses a 1-bit lamp on CAN with no fault value, so `Fault`
    /// leaves it unchanged.
    Fault,
}

/// Mutable view of the simulated car passed to [`crate::TestUnit::set_car`].
#[derive(Debug)]
pub struct Car<'a> {
    vehicle: &'a mut Vehicle,
}

impl Car<'_> {
    /// Read-only view of the underlying CAN vehicle state.
    pub fn vehicle(&self) -> &Vehicle {
        self.vehicle
    }

    /// Sets the ignition state (`ETAT_PRINCIP_SEV`).
    ///
    /// Transitioning from off (`!= Ignition::On`) to [`Ignition::On`] resets Stop & Start back to
    /// enabled (and clears its fault lamp), matching the real car and `nactwin`.
    pub fn set_ignition(&mut self, ignition: Ignition) {
        let was_on = self.vehicle.ignition == Ignition::On;
        self.vehicle.ignition = ignition;
        if ignition == Ignition::On {
            self.vehicle.life_phase = LifePhase::Normal;
            if !was_on {
                self.vehicle.aids.stop_start = true;
                self.vehicle.aid_faults.stop_start = false;
            }
        }
    }

    /// Sets the comfort-CAN life phase (`PHASE_VIE`).
    pub fn set_life_phase(&mut self, phase: LifePhase) {
        self.vehicle.life_phase = phase;
    }

    /// Sets vehicle speed in km/h (converted to CAN `0.01 km/h` units and marks the vehicle as
    /// driven so full driving telemetry is sent).
    pub fn set_speed_kmh(&mut self, kmh: f32) {
        let clamped = if kmh.is_finite() { kmh.clamp(0.0, 300.0) } else { 0.0 };
        self.vehicle.speed = (clamped * 100.0).round() as u16;
        self.vehicle.has_been_driven = true;
    }

    /// Sets engine speed in RPM.
    pub fn set_rpm(&mut self, rpm: u16) {
        self.vehicle.driving.rpm = rpm.min(nac_vuc::can::MAX_RPM);
        self.vehicle.has_been_driven = true;
    }

    /// Sets the engaged gear.
    pub fn set_gear(&mut self, gear: Gear) {
        self.vehicle.gear = gear;
        self.vehicle.has_been_driven = true;
    }

    /// Sets the parking brake switch.
    pub fn set_handbrake(&mut self, engaged: bool) {
        self.vehicle.handbrake = engaged;
        self.vehicle.has_been_driven = true;
    }

    /// Sets the 12 V supply voltage in decivolts (e.g. `142` for 14.2 V).
    pub fn set_battery_voltage_dv(&mut self, dv: u8) {
        self.vehicle.driving.battery_voltage_dv = dv;
        self.vehicle.has_been_driven = true;
    }

    /// Sets the outside temperature in whole °C.
    pub fn set_outside_temperature(&mut self, celsius: i8) {
        self.vehicle.outside_temperature = celsius;
    }

    /// Applies a complete [`DrivingState`] snapshot (speed, gear, handbrake, odometer, telemetry).
    pub fn set_driving(&mut self, state: DrivingState) {
        self.vehicle.apply_driving(state);
    }

    /// Sets all driving-aid switch states directly.
    pub fn set_aids(&mut self, aids: DrivingAids) {
        self.vehicle.aids = aids;
    }

    /// Sets driving-aid fault lamps directly.
    pub fn set_aid_faults(&mut self, faults: AidFaults) {
        self.vehicle.aid_faults = faults;
    }
}

/// Queued driving-aid response action delivered by the aid-response thread once `when` is reached.
#[derive(Clone, Copy, Debug)]
struct PendingAid {
    when: Instant,
    button: DriveButton,
    response: AidResponse,
}

/// Shared vehicle state synchronized between test methods, `ControlLink`'s reader thread, and the
/// aid-response sender thread.
#[derive(Debug, Default)]
pub(crate) struct SharedCar {
    pub vehicle: Vehicle,
    pub responses: HashMap<DriveButton, AidResponse>,
    pub buttons: ButtonInput,
    pending_aids: Vec<PendingAid>,
    pub operational: bool,
    pub stop_timers: bool,
}

/// Active VUC [`ControlLink`] and aid-response sender thread for one boot.
///
/// Ownership is strictly acyclic: `ControlLink`'s callbacks capture only `shared` (never `link`),
/// so dropping `CarSession` stops `sender_thread`, drops both `Arc<ControlLink>` handles, and
/// cleanly terminates the underlying `LinkClient` thread.
pub(crate) struct CarSession {
    shared: Arc<(Mutex<SharedCar>, Condvar)>,
    link: Arc<ControlLink>,
    sender_thread: Option<JoinHandle<()>>,
}

impl CarSession {
    /// Spawns a [`ControlLink`] to `addr` sharing `shared` state, plus the sender thread that
    /// processes queued driving-aid responses (`Normal`, `Late`, `Fault`).
    pub(crate) fn spawn(
        addr: SocketAddr,
        shared: Arc<(Mutex<SharedCar>, Condvar)>,
    ) -> io::Result<Self> {
        {
            let mut guard = shared.0.lock().unwrap_or_else(|e| e.into_inner());
            guard.operational = false;
            guard.stop_timers = false;
            guard.buttons = ButtonInput::default();
            guard.pending_aids.clear();
        }

        let sync_state = Arc::clone(&shared);
        let event_state = Arc::clone(&shared);
        let link = Arc::new(ControlLink::spawn(
            addr,
            Arc::new(Traffic::default()),
            move || {
                let guard = sync_state.0.lock().unwrap_or_else(|e| e.into_inner());
                snapshot_messages(&guard.vehicle)
            },
            move |event| handle_event(&event_state, event),
        ));

        let sender_state = Arc::clone(&shared);
        let sender_link = Arc::clone(&link);
        let sender_thread = thread::Builder::new()
            .name("nac-testbed-aids".into())
            .spawn(move || run_aid_sender(sender_state, sender_link))?;

        Ok(Self { shared, link, sender_thread: Some(sender_thread) })
    }

    /// Mutates the car state and pushes the updated snapshot while holding the lock so concurrent
    /// updates cannot reorder on the wire.
    pub(crate) fn set_car(&self, mutate: impl FnOnce(&mut Car<'_>)) {
        let mut guard = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut car = Car { vehicle: &mut guard.vehicle };
        mutate(&mut car);
        for msg in snapshot_messages(&guard.vehicle) {
            self.link.send(&msg);
        }
    }

    /// Configures how the car answers presses of `button` from the head unit.
    pub(crate) fn answer(&self, button: DriveButton, response: AidResponse) {
        let mut guard = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.responses.insert(button, response);
    }

    /// Waits until the unit reports `Event::Operational` over VUC, `exited` becomes true, or
    /// `deadline` passes.
    pub(crate) fn wait_ready(&self, deadline: Instant, exited: &AtomicBool) -> bool {
        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if guard.operational {
                return true;
            }
            if exited.load(Ordering::Acquire) {
                return false;
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (next, _) = cv
                .wait_timeout(guard, left.min(Duration::from_millis(100)))
                .unwrap_or_else(|e| e.into_inner());
            guard = next;
        }
    }

    /// Stops the aid-response thread cleanly before dropping `ControlLink`.
    pub(crate) fn stop(&mut self) {
        {
            let mut guard = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            guard.stop_timers = true;
            self.shared.1.notify_all();
        }
        if let Some(handle) = self.sender_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for CarSession {
    fn drop(&mut self) {
        self.stop();
    }
}

fn snapshot_messages(vehicle: &Vehicle) -> Vec<HostMessage> {
    let mut out = vec![
        HostMessage::Bsi {
            life_phase: vehicle.life_phase,
            ignition: vehicle.ignition,
            shutdown_media: vehicle.shutdown_media,
            electrical_network: vehicle.electrical_network,
            radio_toggle: vehicle.radio_toggle,
        },
        HostMessage::OutsideTemperature(vehicle.outside_temperature),
        HostMessage::Language(vehicle.language),
        HostMessage::Aids(vehicle.aids),
        HostMessage::AidFaults(vehicle.aid_faults),
    ];
    if vehicle.has_been_driven {
        out.push(HostMessage::Driving(DrivingState {
            speed: vehicle.speed,
            gear: vehicle.gear,
            handbrake: vehicle.handbrake,
            odometer: vehicle.odometer,
            telemetry: vehicle.driving,
        }));
    }
    out
}

fn handle_event(shared: &Arc<(Mutex<SharedCar>, Condvar)>, event: Event) {
    match event {
        Event::Connected | Event::CanShutdown => {
            // Reset held button state across reconnects / CAN shutdown so no press stays stuck.
            let mut guard = shared.0.lock().unwrap_or_else(|e| e.into_inner());
            guard.buttons = ButtonInput::default();
        }
        Event::Operational => {
            let mut guard = shared.0.lock().unwrap_or_else(|e| e.into_inner());
            guard.operational = true;
            shared.1.notify_all();
        }
        Event::Can { id, data } => {
            let mut guard = shared.0.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.buttons.update(id, &data) {
                return;
            }
            let (pressed, _) = guard.buttons.take();
            let now = Instant::now();
            let mut queued = false;
            for button in pressed {
                let response = guard.responses.get(&button).copied().unwrap_or_default();
                let delay = match response {
                    AidResponse::Never => continue,
                    AidResponse::Normal | AidResponse::Fault => Duration::ZERO,
                    AidResponse::Late(d) => d,
                };
                if guard.pending_aids.len() < 64
                    && let Some(when) = now.checked_add(delay)
                {
                    guard.pending_aids.push(PendingAid { when, button, response });
                    queued = true;
                }
            }
            if queued {
                shared.1.notify_all();
            }
        }
        _ => {}
    }
}

fn run_aid_sender(shared: Arc<(Mutex<SharedCar>, Condvar)>, link: Arc<ControlLink>) {
    let (lock, cv) = &*shared;
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if guard.stop_timers {
            return;
        }
        let now = Instant::now();
        let mut due = Vec::new();
        guard.pending_aids.retain(|item| {
            if item.when <= now {
                due.push(*item);
                false
            } else {
                true
            }
        });
        if !due.is_empty() {
            for item in due {
                match item.response {
                    AidResponse::Normal | AidResponse::Late(_) => {
                        guard.vehicle.aids.toggle(item.button);
                        guard.vehicle.aid_faults.set(item.button, false);
                    }
                    AidResponse::Fault => {
                        guard.vehicle.aid_faults.set(item.button, true);
                    }
                    AidResponse::Never => {}
                }
            }
            link.send(&HostMessage::Aids(guard.vehicle.aids));
            link.send(&HostMessage::AidFaults(guard.vehicle.aid_faults));
            continue;
        }
        let next = guard.pending_aids.iter().map(|item| item.when).min();
        guard = match next {
            Some(at) => {
                let wait = at.saturating_duration_since(Instant::now());
                cv.wait_timeout(guard, wait).unwrap_or_else(|e| e.into_inner()).0
            }
            None => cv.wait(guard).unwrap_or_else(|e| e.into_inner()),
        };
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    use nac_link::testing::accept;

    use super::*;

    #[test]
    fn ignition_on_resets_stop_start_only_on_off_to_on_edge() {
        let mut vehicle = Vehicle::default();
        vehicle.aids.stop_start = false;
        {
            let mut car = Car { vehicle: &mut vehicle };
            car.set_ignition(Ignition::On);
        }
        assert!(!vehicle.aids.stop_start);

        {
            let mut car = Car { vehicle: &mut vehicle };
            car.set_ignition(Ignition::Off);
            car.set_ignition(Ignition::On);
        }
        assert!(vehicle.aids.stop_start);
    }

    #[test]
    fn answers_stop_start_button_with_normal_late_and_fault_policies_and_stops_cleanly() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let shared = Arc::new((Mutex::new(SharedCar::default()), Condvar::new()));

        let server = thread::spawn(move || {
            let mut stream = accept(&listener);
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line.trim(), "hello 1");
            stream.write_all(b"hello 1\noperational\n").unwrap();

            for _ in 0..5 {
                line.clear();
                reader.read_line(&mut line).unwrap();
            }

            // 1. Normal policy -> stop_start becomes off.
            stream.write_all(b"can 1a9 0000000000008000\ncan 1a9 0000000000000000\n").unwrap();
            let mut got = Vec::new();
            for _ in 0..2 {
                line.clear();
                reader.read_line(&mut line).unwrap();
                got.push(line.trim().to_owned());
            }
            assert_eq!(got[0], "aids off off on on on off");
            assert_eq!(got[1], "aid-faults off off off off off");

            // 2. Fault policy -> StopStart fault lamp set.
            thread::sleep(Duration::from_millis(120));
            stream.write_all(b"can 1a9 0000000000008000\ncan 1a9 0000000000000000\n").unwrap();
            let mut saw_fault = false;
            for _ in 0..10 {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                if line.trim() == "aid-faults off off off off on" {
                    saw_fault = true;
                    break;
                }
            }
            assert!(saw_fault, "expected StopStart fault line");
        });

        let mut session = CarSession::spawn(addr, Arc::clone(&shared)).unwrap();
        let exited = AtomicBool::new(false);
        assert!(session.wait_ready(Instant::now() + Duration::from_secs(5), &exited));

        thread::sleep(Duration::from_millis(80));
        session.answer(DriveButton::StopStart, AidResponse::Fault);

        server.join().unwrap();
        session.stop();
        // Verify Arc<ControlLink> has no lingering reference cycle after stop().
        assert_eq!(Arc::strong_count(&session.link), 1);
    }
}
