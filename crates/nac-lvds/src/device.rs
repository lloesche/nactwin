//! `/dev/lvds_ts`: the driver's character device, through which the firmware runs the display.
//!
//! `lvds_ts.ko` keeps the link to the display (a UART over the LVDS cable, with frames sent in
//! a fixed schedule of 5 ms slots) and exposes it as a misc device. Its users:
//!
//! - the display manager (`DispMgrDaemon`): brightness, lifecycle phase, defect storing and
//!   reporting, line-fault and message supervision, EMI calibration, and a watchdog on the
//!   driver itself;
//! - the lifecycle manager (NodeStateManager): display on and off, supply degradation;
//! - the trace tools (`lvdstraceapp`, `FilterSetterLVTR`) and a diagnosis service, which
//!   simulates touches by writing commands.
//!
//! [`LvdsDevice`] answers as the driver does on a unit whose display is connected and
//! healthy: the link is up, nothing reports a defect, the supervision waits never end. The
//! commands for the display (brightness, mode, …) have no display to go to; they are kept and
//! reported as [`LvdsEvent::Display`]. Read and poll find nothing, as on the unit.
//!
//! Many of the driver's ioctl numbers don't say how their argument is passed, so the device
//! asks for unrestricted ioctls and moves each command's data as the driver does ([`command`]).

pub mod command;

use std::time::{Duration, Instant};

use nac_cuse::{self as cuse, Device, Operation, Request, errno};

use self::command::{Command, ERROR_ARRAY_SIZE, TRACE_FILTERS};
use crate::panel::{FINGERS, Frame, Point};
use crate::protocol::DisplayMode;

/// The device's name: `/dev/lvds_ts`.
pub const DEVICE: &str = "lvds_ts";

/// What the driver tells about the firmware's use of the device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LvdsEvent {
    /// The device exists.
    Created,
    /// A command for the display changed one of its settings.
    Display { setting: &'static str, value: u32 },
    /// Display mode changed (`SetDisplayMode`).
    DisplayMode(DisplayMode),
    /// Display power changed (`SetDisplayPower`).
    DisplayPower(bool),
    /// Touches count (the display was switched on) or not (switched off).
    TouchEnabled(bool),
    /// Only simulated touches count, or the display's again.
    Simulation(bool),
    /// A simulated frame from the display, to go the way of the display's frames.
    SimulatedFrame(Frame),
    /// A simulated frame to report at once, bypassing the look-ahead (the `a` command).
    SimulatedDirect(Frame),
}

/// The line-fault counters' range.
const LINE_FAULT_MAX: u32 = 20;
/// The driver's limit for the count of absent displays (`gC_Absent_LVDS_MAX`).
const ABSENT_MAX: u32 = 0x1c;
/// The product id and version the driver reports.
const PRODUCT: [u8; 4] = [3, 6, 6, 4];
/// The driver's monotonic timer fires every 5 ms.
const SLOT_MILLIS: u128 = 5;
/// The driver wraps its tick counter at INT_MAX.
const TICK_MODULUS: u128 = i32::MAX as u128;
/// The scheduler's progress marker while it runs (the driver's `geMsgSchedulerState`).
const SCHEDULER_RUNNING: u32 = 1;
/// The gateway to the VUC, idle (it waits for frames to pass on).
const GATEWAY_IDLE: u32 = 2;
/// The lifecycle state after the display was switched off.
const LIFECYCLE_OFF: u32 = 3;
/// The longest write command.
const MAX_WRITE: usize = 1024;
/// The simulation's default resolution.
const SIMULATION_RESOLUTION: (u32, u32) = (800, 800);

/// The driver's timer tick: zero on the first 5 ms expiry, wrapping at `INT_MAX`. The
/// firmware reduces it modulo 20 itself to pick a scheduler slot.
fn timer_tick(elapsed: Duration) -> u32 {
    let expirations = elapsed.as_millis() / SLOT_MILLIS;
    (expirations.saturating_sub(1) % TICK_MODULUS) as u32
}

/// The device's state.
#[derive(Debug)]
pub struct LvdsDevice {
    started: Instant,
    next_handle: u64,
    /// `gDriverLcsState`: 0 running, [`LIFECYCLE_OFF`] after the display was switched off.
    lifecycle: u32,
    alive: bool,
    line_faults: [u32; 2],
    absent: u32,
    trace_filters: Vec<u32>,
    simulation: bool,
    simulation_resolution: (u32, u32),
    /// Ioctls waiting for a change that a healthy display never makes.
    waiting: Vec<u64>,
}

impl LvdsDevice {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            next_handle: 1,
            lifecycle: 0,
            alive: true,
            line_faults: [0; 2],
            absent: 0,
            trace_filters: Vec::new(),
            simulation: false,
            simulation_resolution: SIMULATION_RESOLUTION,
            waiting: Vec::new(),
        }
    }

    /// An ioctl with its argument at hand: the answer, or `None` to leave it waiting.
    fn ioctl(
        &mut self,
        unique: u64,
        command: Command,
        arg: u64,
        input: &[u8],
        events: &mut Vec<LvdsEvent>,
    ) -> Option<Vec<u8>> {
        use Command::*;
        let value = arg as u32;
        let byte = |data: &[u8]| data.first().copied().unwrap_or_default();
        let word = |data: &[u8]| {
            data.get(..4).map_or(0, |b| u32::from_le_bytes(b.try_into().expect("four bytes")))
        };
        let ok = || cuse::ioctl_reply(unique, 0, &[]);
        let fail = |error| cuse::error_reply(unique, error);
        let give = |data: &[u8]| cuse::ioctl_reply(unique, 0, data);
        let give_word = |v: u32| cuse::ioctl_reply(unique, 0, &v.to_le_bytes());
        let mut display = |setting, value| {
            events.push(LvdsEvent::Display { setting, value });
        };
        Some(match command {
            SetBrightness if value & 0xff > 199 => fail(errno::EINVAL),
            SetBrightness => {
                display("brightness", value & 0xff);
                ok()
            }
            SetDisplayMode => match DisplayMode::from_raw(value) {
                Some(mode) => {
                    events.push(LvdsEvent::DisplayMode(mode));
                    ok()
                }
                None => fail(errno::EINVAL),
            },
            SetLifecyclePhase if value & 0xff == 0xff => fail(errno::EINVAL),
            SetLifecyclePhase => {
                display("lifecycle phase", value & 0xff);
                ok()
            }
            ClearDefects | StoreDefects | SetComOff | SetMuxSupervision => {
                let setting = match command {
                    ClearDefects => "clear defects",
                    StoreDefects => "store defects",
                    SetComOff => "communication off",
                    _ => "MUX supervision",
                };
                display(setting, u32::from(value != 0));
                ok()
            }
            SetSupply if !(1..=3).contains(&value) => fail(errno::EINVAL),
            SetSupply => {
                display("supply", value);
                ok()
            }
            SetDisplayPower => {
                match value {
                    0 => {
                        self.lifecycle = LIFECYCLE_OFF;
                        events.push(LvdsEvent::DisplayPower(false));
                        events.push(LvdsEvent::TouchEnabled(false));
                    }
                    1 => {
                        self.lifecycle = 0;
                        events.push(LvdsEvent::DisplayPower(true));
                        events.push(LvdsEvent::TouchEnabled(true));
                    }
                    _ => {}
                }
                ok()
            }
            SetMessageSupervision | StartLineFaultCheck => ok(),
            // A healthy display: no defects, no missing answers, no line faults.
            GetVideoTimingDefect
            | GetInfoTactileDefect
            | GetMissingSlave
            | StopMessageSupervision => give(&[0]),
            GetInfoTactileState => give(&[1]),
            GetDriverAlive => give(&[self.alive.into()]),
            SetDriverAlive => {
                self.alive = byte(input) != 0;
                ok()
            }
            GetLifecycleState => give_word(self.lifecycle),
            GetSlotIndex => give_word(timer_tick(self.started.elapsed())),
            GetNetworkLinked | GetFirstConnection => give_word(1),
            GetLineFaultBlocked => give_word(0),
            GetGatewayState => give_word(GATEWAY_IDLE),
            GetSchedulerState => give_word(SCHEDULER_RUNNING),
            GetLineFaults1 | StopLineFaultCheck => give_word(self.line_faults[0]),
            GetLineFaults2 => give_word(self.line_faults[1]),
            SetLineFaults1 | SetLineFaults2 => {
                let counter = usize::from(command == SetLineFaults2);
                self.line_faults[counter] = word(input).min(LINE_FAULT_MAX);
                ok()
            }
            GetAbsentCount => give_word(self.absent),
            SetAbsentCount => {
                self.absent = word(input).min(ABSENT_MAX);
                ok()
            }
            SetEmiCalibration => match emi_calibration(input) {
                Some(()) => ok(),
                None => fail(errno::ENODATA),
            },
            // The step runs in the next slot of the schedule; the link has no errors.
            PrbsTest => give(&[&input[..4], &[0; 4]].concat()),
            GetProduct => give(&PRODUCT),
            // The trace ring is empty: no bytes available.
            ReadTrace => ok(),
            GetErrorArray => give(&[0; ERROR_ARRAY_SIZE]),
            AddTraceFilter => {
                let filter = word(input);
                if self.trace_filters.len() == TRACE_FILTERS || self.trace_filters.contains(&filter)
                {
                    fail(errno::EINVAL)
                } else {
                    self.trace_filters.push(filter);
                    ok()
                }
            }
            RemoveTraceFilter => {
                match word(input) {
                    u32::MAX => self.trace_filters.clear(),
                    index if (index as usize) < self.trace_filters.len() => {
                        self.trace_filters.remove(index as usize);
                    }
                    _ => return Some(fail(errno::EINVAL)),
                }
                ok()
            }
            GetTraceFilters => {
                let mut list = [0u8; 4 * TRACE_FILTERS];
                for (slot, filter) in list.chunks_mut(4).zip(&self.trace_filters) {
                    slot.copy_from_slice(&filter.to_le_bytes());
                }
                give(&list)
            }
            WaitDisplayState | WaitMissingSlave | WaitLineFault => {
                self.waiting.push(unique);
                return None;
            }
        })
    }

    /// A write: a touch simulation command (`a` to `e`, then comma-separated numbers).
    fn write(&mut self, data: &[u8], events: &mut Vec<LvdsEvent>) -> Result<(), i32> {
        if data.is_empty() || data.len() > MAX_WRITE {
            return Err(errno::EMSGSIZE);
        }
        let text = std::str::from_utf8(data).map_err(|_| errno::EINVAL)?;
        let command = text.as_bytes()[0];
        let numbers: Vec<u32> = text[1..]
            .trim_start_matches(|c: char| c == ',' || c.is_whitespace())
            .split(',')
            .map(|number| number.trim_matches(|c: char| c.is_whitespace() || c == '\0'))
            .filter(|number| !number.is_empty())
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| errno::EINVAL)?;
        if command == b'b' {
            let &[on] = &numbers[..] else { return Err(errno::EINVAL) };
            self.simulation = on != 0;
            events.push(LvdsEvent::Simulation(self.simulation));
            return Ok(());
        }
        if !(b'a'..=b'e').contains(&command) {
            return Err(errno::EINVAL);
        }
        if !self.simulation {
            return Err(errno::EPERM);
        }
        if command == b'c' {
            let &[1, x, y] = &numbers[..] else { return Err(errno::EINVAL) };
            self.simulation_resolution = (x, y);
            return Ok(());
        }
        let fingers = self.simulated_fingers(&numbers).ok_or(errno::EINVAL)?;
        match (command, fingers.len()) {
            (b'a', _) | (b'd', 1) | (b'e', FINGERS) => {}
            _ => return Err(errno::EINVAL),
        }
        // The driver puts the numbers into a frame as they are: the resolution only bounds them.
        let mut frame = Frame::default();
        frame.fingers[..fingers.len()].copy_from_slice(&fingers);
        events.push(match command {
            b'a' => LvdsEvent::SimulatedDirect(frame),
            _ => LvdsEvent::SimulatedFrame(frame),
        });
        Ok(())
    }

    /// The fingers of a simulation command: groups of pressed (0 or 1), x and y below the
    /// simulation's resolution; one to five of them.
    fn simulated_fingers(&self, numbers: &[u32]) -> Option<Vec<Option<Point>>> {
        if numbers.is_empty() || !numbers.len().is_multiple_of(3) || numbers.len() > 3 * FINGERS {
            return None;
        }
        let (width, height) = self.simulation_resolution;
        numbers
            .chunks(3)
            .map(|finger| {
                let &[pressed, x, y] = finger else { return None };
                if pressed > 1 || x >= width || y >= height {
                    return None;
                }
                let point = Point { x: u16::try_from(x).ok()?, y: u16::try_from(y).ok()? };
                Some((pressed == 1).then_some(point))
            })
            .collect()
    }
}

impl Default for LvdsDevice {
    fn default() -> Self {
        Self::new()
    }
}

/// Checks an EMI calibration (`{spread spectrum, equalisation, pre-emphasis, b3, mask}`): the
/// mask selects the values to set, each within its range.
fn emi_calibration(input: &[u8]) -> Option<()> {
    let &[spread, equalisation, preemphasis, b3, mask] = input else { return None };
    let fields = [(1, spread, 15), (0, equalisation, 7), (3, preemphasis, 3), (2, b3, 11)];
    let valid = fields.iter().all(|&(bit, value, max)| mask & (1 << bit) == 0 || value <= max);
    (mask & 0x0f != 0 && valid).then_some(())
}

impl Device for LvdsDevice {
    type Event = LvdsEvent;

    fn name(&self) -> &str {
        DEVICE
    }

    fn handle(&mut self, request: &Request) -> cuse::Outcome<LvdsEvent> {
        let unique = request.unique;
        let mut outcome = cuse::Outcome::default();
        let answer = match request.operation {
            Operation::Init { minor, .. } => {
                outcome.events.push(LvdsEvent::Created);
                Some(cuse::init_reply(unique, minor, cuse::CUSE_UNRESTRICTED_IOCTL, DEVICE))
            }
            Operation::Open => {
                let handle = self.next_handle;
                self.next_handle += 1;
                Some(cuse::open_reply(unique, handle))
            }
            // Nothing to read, never anything to poll for.
            Operation::Read { .. } => Some(cuse::read_reply(unique, &[])),
            Operation::Poll { .. } => Some(cuse::poll_reply(unique, 0)),
            Operation::Write { data, .. } => Some(match self.write(data, &mut outcome.events) {
                Ok(()) => cuse::write_reply(unique, data.len() as u32),
                Err(error) => cuse::error_reply(unique, error),
            }),
            Operation::Ioctl { command, arg, input, output_size, .. } => {
                match Command::from_number(command) {
                    // The driver's answer to a command it doesn't know, with the link up.
                    None => Some(cuse::error_reply(unique, errno::EPERM)),
                    Some(command) => {
                        match command.argument().staging(unique, arg, input, output_size) {
                            Some(answer) => Some(answer),
                            None => self.ioctl(unique, command, arg, input, &mut outcome.events),
                        }
                    }
                }
            }
            Operation::Flush { .. } | Operation::Release { .. } => Some(cuse::empty_reply(unique)),
            Operation::Interrupt { unique: interrupted } => {
                let position = self.waiting.iter().position(|&waiting| waiting == interrupted);
                position.map(|position| {
                    self.waiting.remove(position);
                    cuse::error_reply(interrupted, errno::EINTR)
                })
            }
            Operation::Other { .. } => Some(cuse::error_reply(unique, errno::ENOSYS)),
        };
        outcome.answers.extend(answer);
        outcome
    }
}

#[cfg(test)]
mod tests {
    use nac_cuse::opcode;
    use nac_cuse::testing::{ioctl_in, request, write_in};

    use super::*;

    fn call(
        device: &mut LvdsDevice,
        opcode: u32,
        unique: u64,
        args: &[u8],
    ) -> cuse::Outcome<LvdsEvent> {
        device.handle(&Request::parse(&request(opcode, unique, args)).unwrap())
    }

    /// An ioctl as an unrestricted CUSE device sees it: first without data, then (if the
    /// device asks) again with `memory` copied in. Returns the final answer (none while the
    /// command waits) and the events.
    fn ioctl(
        device: &mut LvdsDevice,
        command: impl Into<u32>,
        arg: u64,
        memory: &[u8],
    ) -> (Vec<u8>, Vec<LvdsEvent>) {
        let command = command.into();
        let first = call(device, opcode::IOCTL, 1, &ioctl_in(1, command, arg, &[], 0));
        let Some(answer) = first.answers.first() else { return (Vec::new(), first.events) };
        if answer.len() < 24 || u32_at(answer, 20) == 0 {
            return (answer.clone(), first.events);
        }
        let (inputs, outputs) = (u32_at(answer, 24), u32_at(answer, 28));
        let size = |index: u32| {
            u64::from_le_bytes(answer[40 + 16 * index as usize..][..8].try_into().unwrap()) as usize
        };
        let input = if inputs > 0 { &memory[..size(0)] } else { &[][..] };
        let output = if outputs > 0 { size(inputs) as u32 } else { 0 };
        let second = call(device, opcode::IOCTL, 2, &ioctl_in(1, command, arg, input, output));
        (second.answers.first().cloned().unwrap_or_default(), second.events)
    }

    fn u32_at(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
    }

    /// An ioctl answer's error, result and data.
    fn outcome(answer: &[u8]) -> (i32, i32, Vec<u8>) {
        let error = -i32::from_le_bytes(answer[4..8].try_into().unwrap());
        if error != 0 {
            return (error, 0, Vec::new());
        }
        (0, i32::from_le_bytes(answer[16..20].try_into().unwrap()), answer[32..].to_vec())
    }

    #[test]
    fn the_device_asks_for_unrestricted_ioctls() {
        let mut device = LvdsDevice::new();
        let init = call(
            &mut device,
            opcode::CUSE_INIT,
            1,
            &[7, 0, 0, 0, 39, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        );
        assert_eq!(init.events, [LvdsEvent::Created]);
        assert_eq!(u32_at(&init.answers[0], 28), cuse::CUSE_UNRESTRICTED_IOCTL);
        assert!(init.answers[0].ends_with(b"DEVNAME=lvds_ts\0"));
    }

    #[test]
    fn the_display_manager_finds_a_healthy_display() {
        let mut device = LvdsDevice::new();
        let word = |device: &mut LvdsDevice, command: Command| {
            let (error, result, data) = outcome(&ioctl(device, command, 0x1000, &[]).0);
            assert_eq!((error, result), (0, 0), "{command:?}");
            u32::from_le_bytes(data.try_into().unwrap())
        };
        let byte = |device: &mut LvdsDevice, command: Command| {
            let (error, _, data) = outcome(&ioctl(device, command, 0x1000, &[]).0);
            assert_eq!(error, 0);
            data[0]
        };
        assert_eq!(byte(&mut device, Command::GetDriverAlive), 1);
        assert_eq!(word(&mut device, Command::GetNetworkLinked), 1);
        assert_eq!(word(&mut device, Command::GetFirstConnection), 1);
        assert_eq!(word(&mut device, Command::GetLineFaultBlocked), 0);
        assert_eq!(word(&mut device, Command::GetLifecycleState), 0);
        assert_eq!(byte(&mut device, Command::GetVideoTimingDefect), 0);
        assert_eq!(byte(&mut device, Command::GetInfoTactileDefect), 0);
        assert_eq!(byte(&mut device, Command::GetInfoTactileState), 1);
        assert_eq!(word(&mut device, Command::GetLineFaults1), 0);

        device.started -= Duration::from_secs(1);
        assert!(word(&mut device, Command::GetSlotIndex) >= 199);
    }

    #[test]
    fn the_first_timer_expiry_publishes_zero() {
        assert_eq!(timer_tick(Duration::ZERO), 0);
        assert_eq!(timer_tick(Duration::from_millis(5)), 0);
        assert_eq!(timer_tick(Duration::from_micros(9_999)), 0);
        assert_eq!(timer_tick(Duration::from_millis(10)), 1);
    }

    #[test]
    fn the_timer_wraps_at_int_max() {
        let last = Duration::from_millis(5 * i32::MAX as u64);
        assert_eq!(timer_tick(last), i32::MAX as u32 - 1);
        assert_eq!(timer_tick(last + Duration::from_millis(5)), 0);
    }

    #[test]
    fn the_watchdog_sees_progress_at_every_phase_of_the_message_table() {
        for phase in 0..100 {
            let start = Duration::from_millis(100 + phase);
            let first = timer_tick(start);
            for retry in 0..=10 {
                let poll = start + Duration::from_secs(1 + 5 * retry);
                let expected = first + 200 + 1_000 * retry as u32;
                assert_eq!(timer_tick(poll), expected);
                // Allow up to 4.3 ms of accumulated poll delay over ten retries.
                let delayed = poll + Duration::from_micros(430 * retry);
                assert!((expected..=expected + 1).contains(&timer_tick(delayed)));
            }
        }
    }

    #[test]
    fn values_passed_directly_set_the_display() {
        let mut device = LvdsDevice::new();
        let (answer, events) = ioctl(&mut device, Command::SetBrightness, 0x52, &[]);
        assert_eq!(outcome(&answer), (0, 0, Vec::new()));
        assert_eq!(events, [LvdsEvent::Display { setting: "brightness", value: 0x52 }]);
        assert_eq!(
            outcome(&ioctl(&mut device, Command::SetBrightness, 200, &[]).0).0,
            errno::EINVAL
        );
        let (_, events) = ioctl(&mut device, Command::SetDisplayMode, 1, &[]);
        assert_eq!(events, [LvdsEvent::DisplayMode(DisplayMode::On)]);
        assert_eq!(
            outcome(&ioctl(&mut device, Command::SetDisplayMode, 3, &[]).0).0,
            errno::EINVAL
        );
    }

    #[test]
    fn switching_the_display_off_stops_touch() {
        let mut device = LvdsDevice::new();
        let (_, events) = ioctl(&mut device, Command::SetDisplayPower, 0, &[]);
        assert_eq!(events, [LvdsEvent::DisplayPower(false), LvdsEvent::TouchEnabled(false)]);
        let (answer, _) = ioctl(&mut device, Command::GetLifecycleState, 0x1000, &[]);
        assert_eq!(outcome(&answer).2, LIFECYCLE_OFF.to_le_bytes());
        let (_, events) = ioctl(&mut device, Command::SetDisplayPower, 1, &[]);
        assert_eq!(events, [LvdsEvent::DisplayPower(true), LvdsEvent::TouchEnabled(true)]);
    }

    #[test]
    fn values_read_from_the_caller_are_kept() {
        let mut device = LvdsDevice::new();
        ioctl(&mut device, Command::SetLineFaults2, 0x1000, &25u32.to_le_bytes());
        let (answer, _) = ioctl(&mut device, Command::GetLineFaults2, 0x1000, &[]);
        assert_eq!(outcome(&answer).2, LINE_FAULT_MAX.to_le_bytes(), "clamped");
        ioctl(&mut device, Command::SetDriverAlive, 0x1000, &[0]);
        assert_eq!(outcome(&ioctl(&mut device, Command::GetDriverAlive, 0x1000, &[]).0).2, [0]);
        let missing = ioctl(&mut device, Command::GetDriverAlive, 0, &[]).0;
        assert_eq!(outcome(&missing).0, errno::EINVAL, "no memory to write to");
    }

    #[test]
    fn supervision_waits_until_interrupted() {
        let mut device = LvdsDevice::new();
        let waiting = call(
            &mut device,
            opcode::IOCTL,
            7,
            &ioctl_in(1, Command::WaitDisplayState.into(), 0x1000, &[], 4),
        );
        assert!(waiting.answers.is_empty());
        let interrupt = call(&mut device, opcode::INTERRUPT, 8, &7u64.to_le_bytes());
        assert_eq!(outcome(&interrupt.answers[0]).0, errno::EINTR);
        assert!(call(&mut device, opcode::INTERRUPT, 9, &7u64.to_le_bytes()).answers.is_empty());
    }

    #[test]
    fn every_command_is_answered() {
        for &command in Command::ALL {
            let mut device = LvdsDevice::new();
            let (answer, _) = ioctl(&mut device, command, 0x1000, &[0; 8]);
            // A supervision wait gets no answer; every other command one of its own.
            if !answer.is_empty() {
                assert_ne!(outcome(&answer).0, errno::EPERM, "{command:?}");
            }
        }
    }

    #[test]
    fn unknown_commands_are_refused_as_the_driver_does() {
        let mut device = LvdsDevice::new();
        assert_eq!(outcome(&ioctl(&mut device, 0x8004_74bc_u32, 0x1000, &[]).0).0, errno::EPERM);
    }

    #[test]
    fn trace_filters_are_listed() {
        let mut device = LvdsDevice::new();
        ioctl(&mut device, Command::AddTraceFilter, 0x1000, &7u32.to_le_bytes());
        let duplicate = ioctl(&mut device, Command::AddTraceFilter, 0x1000, &7u32.to_le_bytes()).0;
        assert_eq!(outcome(&duplicate).0, errno::EINVAL);
        let list = outcome(&ioctl(&mut device, Command::GetTraceFilters, 0x1000, &[]).0).2;
        assert_eq!(&list[..8], &[7, 0, 0, 0, 0, 0, 0, 0]);
        ioctl(&mut device, Command::RemoveTraceFilter, 0x1000, &u32::MAX.to_le_bytes());
        let list = outcome(&ioctl(&mut device, Command::GetTraceFilters, 0x1000, &[]).0).2;
        assert_eq!(list, [0; 24]);
    }

    fn write(device: &mut LvdsDevice, text: &str) -> (i32, Vec<LvdsEvent>) {
        let outcome = call(device, opcode::WRITE, 1, &write_in(1, text.as_bytes()));
        let error = -i32::from_le_bytes(outcome.answers[0][4..8].try_into().unwrap());
        (error, outcome.events)
    }

    #[test]
    fn touches_are_simulated_by_writing_commands() {
        let mut device = LvdsDevice::new();
        assert_eq!(write(&mut device, "d, 1, 400, 240").0, errno::EPERM, "simulation is off");
        assert_eq!(write(&mut device, "b,1").1, [LvdsEvent::Simulation(true)]);
        let (error, events) = write(&mut device, "d, 1, 400, 240");
        assert_eq!(error, 0);
        let mut frame = Frame::default();
        frame.fingers[0] = Some(Point { x: 400, y: 240 });
        assert_eq!(events, [LvdsEvent::SimulatedFrame(frame)]);
        assert_eq!(write(&mut device, "d, 1, 800, 240").0, errno::EINVAL, "off the panel");
        assert_eq!(write(&mut device, "d, 2, 1, 1").0, errno::EINVAL);
        assert_eq!(write(&mut device, "e,1,1,1").0, errno::EINVAL, "five fingers expected");
        let (_, events) = write(&mut device, "a,1,10,20,0,0,0");
        let LvdsEvent::SimulatedDirect(frame) = events[0] else { panic!("{events:?}") };
        assert_eq!(frame.fingers[..2], [Some(Point { x: 10, y: 20 }), None]);

        // The resolution bounds the numbers; the driver doesn't scale them, so a larger one
        // lets through what the display never sends (reported as y = 800 - 900, as on the unit).
        assert_eq!(write(&mut device, "c,1,1000,1000").0, 0);
        let (error, events) = write(&mut device, "d,1,900,900");
        assert_eq!(error, 0);
        let LvdsEvent::SimulatedFrame(frame) = events[0] else { panic!("{events:?}") };
        assert_eq!(frame.fingers[0], Some(Point { x: 900, y: 900 }));
        assert_eq!(write(&mut device, "d,1,1000,10").0, errno::EINVAL);
        assert_eq!(write(&mut device, "x,1").0, errno::EINVAL);
        assert_eq!(write(&mut device, "").0, errno::EMSGSIZE);
    }
}
