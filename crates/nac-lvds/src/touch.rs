//! The driver's touch path: what `lvds_ts.ko` makes of the display's frames.
//!
//! From the driver's `SendCoordsToKernelInputCore` (firmware 21.08.90.52):
//!
//! - A contact counts only while the driver manages touch commands (the display is switched
//!   on, see [`TouchPath::set_enabled`]); its `y` is turned to count from the top
//!   (`800 - y`).
//! - **Handwriting** gets every frame at once.
//! - The frame also enters a look-ahead of [`LOOKAHEAD`] frames; the frame leaving it goes to
//!   one of the **gesture** devices, 90 ms late. The device is chosen when a touch begins and
//!   kept until a frame without contacts: **Global Gestures** if any frame of the look-ahead
//!   has three fingers or more, otherwise **Local Gestures**. So a touch that becomes a
//!   three-finger gesture within 100 ms goes to the global device from its start.
//! - Each frame is reported in full: every finger slot with its state (a new tracking id
//!   when a contact begins, -1 when it ends) and position, then the pointer emulation of
//!   `input_mt_sync_frame` (`BTN_TOUCH`, the finger-count tools, `ABS_X`/`ABS_Y` of the oldest
//!   contact), then `SYN_REPORT`.
//!
//! [`Reporter`] also does what the input core does to a device's events before clients read
//! them (values that didn't change are dropped, `ABS_MT_SLOT` is sent only before a slot whose
//! values change), so the events it returns are exactly what a client reads.

use std::collections::VecDeque;

use crate::input::{
    ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_SLOT, ABS_MT_TRACKING_ID, ABS_X, ABS_Y, BTN_TOUCH,
    EV_ABS, EV_KEY, EV_SYN, Event, FINGER_TOOLS, InputDevice, SYN_REPORT, TRACKING_ID_MAX,
};
use crate::panel::{FINGERS, Frame, UNITS};

/// The frames the driver holds back to choose the gesture device.
pub const LOOKAHEAD: usize = 10;

/// The driver's frame counters stop at this.
const COUNT_LIMIT: u8 = 10;

/// Where a frame comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The display, over the link.
    Display,
    /// A test writing to `/dev/lvds_ts` (see [`crate::device`]).
    Simulation,
}

/// The events for each device a frame produced (devices without events left out).
pub type Reports = Vec<(InputDevice, Vec<Event>)>;

/// Contact positions as a device reports them, by finger slot.
type Contacts = [Option<(i32, i32)>; FINGERS];

/// The driver's touch state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TouchPath {
    /// The driver manages touch commands (`manageTouchScreenCommands == 1`).
    enabled: bool,
    /// Only simulated frames count (`gSuppressTouchRealEvents`).
    simulation: bool,
    lookahead: VecDeque<Frame>,
    /// Frames in the look-ahead with three fingers or more, and with one or two.
    many_fingers: u8,
    few_fingers: u8,
    /// Frames without a touch, as the driver counts them.
    idle: u8,
    /// The gesture device of the touch in progress.
    gestures: Option<InputDevice>,
    local: Reporter,
    global: Reporter,
    handwriting: Reporter,
}

impl Default for TouchPath {
    /// The driver of a display that has been sending frames for a while.
    fn default() -> Self {
        Self {
            enabled: true,
            simulation: false,
            lookahead: std::iter::repeat_n(Frame::default(), LOOKAHEAD - 1).collect(),
            many_fingers: 0,
            few_fingers: 0,
            idle: 0,
            gestures: None,
            local: Reporter::default(),
            global: Reporter::default(),
            handwriting: Reporter::default(),
        }
    }
}

impl TouchPath {
    /// Whether contacts count: the driver stops when the display is switched off and resumes
    /// when it is switched on.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Whether only simulated frames count.
    pub fn set_simulation(&mut self, simulation: bool) {
        self.simulation = simulation;
    }

    /// Takes a frame; returns the events it makes the devices report.
    pub fn frame(&mut self, frame: Frame, source: Source) -> Reports {
        if source == Source::Display && self.simulation {
            return Reports::new();
        }
        let touched = frame.count() != 0;
        let frame = if self.enabled { frame } else { Frame::default() };
        if !touched && self.idle < COUNT_LIMIT {
            self.idle += 1;
        }
        self.lookahead.push_back(frame);
        match frame.count() {
            0 => {}
            1 | 2 => bump(&mut self.few_fingers),
            _ => bump(&mut self.many_fingers),
        }
        let mut reports = Reports::new();
        let mut report = |device, events: Vec<Event>| {
            if !events.is_empty() {
                reports.push((device, events));
            }
        };
        report(InputDevice::Handwriting, self.handwriting.report(&contacts(&frame)));

        if self.lookahead.len() == LOOKAHEAD {
            let delayed = self.lookahead.pop_front().expect("the look-ahead is full");
            if delayed.count() != 0 {
                self.idle = 0;
            } else {
                if self.idle >= COUNT_LIMIT {
                    (self.idle, self.many_fingers, self.few_fingers) = (0, 0, 0);
                }
                self.idle = self.idle.saturating_sub(1);
            }
            let many = self.many_fingers != 0;
            let device = *self.gestures.get_or_insert(if many {
                InputDevice::GlobalGestures
            } else {
                InputDevice::LocalGestures
            });
            match delayed.count() {
                0 => self.gestures = None,
                1 | 2 => self.few_fingers = self.few_fingers.saturating_sub(1),
                _ => self.many_fingers = self.many_fingers.saturating_sub(1),
            }
            let reporter = match device {
                InputDevice::GlobalGestures => &mut self.global,
                _ => &mut self.local,
            };
            report(device, reporter.report(&contacts(&delayed)));
        }
        reports
    }

    /// Reports a simulated frame directly, as the driver's `a` command does
    /// (`touchSimStateMachine`), without the look-ahead: on Handwriting one slot at a time, each
    /// followed by the frame's sync, the count of the fingers so far and a report; then on the
    /// gesture device for that many fingers, all slots and one report.
    pub fn direct(&mut self, frame: &Frame) -> Reports {
        let contacts = contacts(frame);
        let mut handwriting = Vec::new();
        let mut fingers = 0;
        for (index, contact) in contacts.iter().enumerate() {
            self.handwriting.slot(index, *contact, &mut handwriting);
            fingers += usize::from(contact.is_some());
            self.handwriting.sync_frame(&mut handwriting);
            self.handwriting.finger_count(fingers, &mut handwriting);
            self.handwriting.syn(&mut handwriting);
        }
        let (device, reporter) = if fingers > 2 {
            (InputDevice::GlobalGestures, &mut self.global)
        } else {
            (InputDevice::LocalGestures, &mut self.local)
        };
        let gestures = reporter.report(&contacts);
        [(InputDevice::Handwriting, handwriting), (device, gestures)]
            .into_iter()
            .filter(|(_, events)| !events.is_empty())
            .collect()
    }

    /// Nothing changes until a finger touches: another frame without one would report nothing
    /// and leave the state as it is. The display's frames needn't be followed then.
    pub fn is_settled(&self) -> bool {
        let mut next = self.clone();
        next.frame(Frame::default(), Source::Display).is_empty() && next == *self
    }
}

fn bump(count: &mut u8) {
    if *count < COUNT_LIMIT {
        *count += 1;
    }
}

/// The positions a frame's contacts are reported at: `y` turned to count from the top.
fn contacts(frame: &Frame) -> Contacts {
    frame.fingers.map(|finger| {
        finger.map(|point| (i32::from(point.x), i32::from(UNITS) - i32::from(point.y)))
    })
}

/// One input device's multi-touch state, as the kernel keeps it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Reporter {
    slots: [Slot; FINGERS],
    /// The slot the last slot event named.
    current: usize,
    /// The next tracking id, counting on past its largest value (`mt->trkid`).
    next_id: i32,
    touch: bool,
    tools: [bool; FINGERS],
    x: i32,
    y: i32,
    /// Events were sent since the last `SYN_REPORT`.
    unsynced: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Slot {
    id: i32,
    x: i32,
    y: i32,
}

impl Default for Slot {
    fn default() -> Self {
        Self { id: -1, x: 0, y: 0 }
    }
}

impl Reporter {
    /// Reports a frame's contacts as the frame path does; returns the events clients read.
    fn report(&mut self, contacts: &Contacts) -> Vec<Event> {
        let mut events = Vec::new();
        for (index, contact) in contacts.iter().enumerate() {
            self.slot(index, *contact, &mut events);
        }
        self.sync_frame(&mut events);
        self.finger_count(contacts.iter().flatten().count(), &mut events);
        self.syn(&mut events);
        events
    }

    /// `input_mt_slot` and `input_mt_report_slot_state` for one slot, and its position.
    fn slot(&mut self, index: usize, contact: Option<(i32, i32)>, events: &mut Vec<Event>) {
        match contact {
            Some((x, y)) => {
                let mut id = self.slots[index].id;
                if id < 0 {
                    id = self.next_id & i32::from(TRACKING_ID_MAX);
                    self.next_id = self.next_id.wrapping_add(1);
                }
                self.slot_value(index, ABS_MT_TRACKING_ID, id, events);
                self.slot_value(index, ABS_MT_POSITION_X, x, events);
                self.slot_value(index, ABS_MT_POSITION_Y, y, events);
            }
            None => self.slot_value(index, ABS_MT_TRACKING_ID, -1, events),
        }
    }

    /// `input_mt_sync_frame`: the pointer emulation (`use_count`), the single-touch view of
    /// the active slots.
    fn sync_frame(&mut self, events: &mut Vec<Event>) {
        const SIGN: i32 = (TRACKING_ID_MAX as i32 + 1) >> 1;
        let mut oldest = None;
        let mut oldest_id = self.next_id;
        let mut count = 0;
        for slot in self.slots.iter().filter(|slot| slot.id >= 0) {
            if slot.id.wrapping_sub(oldest_id) & SIGN != 0 {
                oldest = Some(*slot);
                oldest_id = slot.id;
            }
            count += 1;
        }
        let touch = count > 0;
        if touch != self.touch {
            self.touch = touch;
            self.emit(Event::new(EV_KEY, BTN_TOUCH, touch.into()), events);
        }
        self.finger_count(count, events);
        if let Some(slot) = oldest {
            if slot.x != self.x {
                self.x = slot.x;
                self.emit(Event::new(EV_ABS, ABS_X, slot.x), events);
            }
            if slot.y != self.y {
                self.y = slot.y;
                self.emit(Event::new(EV_ABS, ABS_Y, slot.y), events);
            }
        }
    }

    /// `input_mt_report_finger_count`: the tool of `count` fingers held, the others released.
    fn finger_count(&mut self, count: usize, events: &mut Vec<Event>) {
        for (index, tool) in FINGER_TOOLS.into_iter().enumerate() {
            let held = count == index + 1;
            if held != self.tools[index] {
                self.tools[index] = held;
                self.emit(Event::new(EV_KEY, tool, held.into()), events);
            }
        }
    }

    /// `SYN_REPORT`, which the input core passes on only after events.
    fn syn(&mut self, events: &mut Vec<Event>) {
        if std::mem::take(&mut self.unsynced) {
            events.push(Event::new(EV_SYN, SYN_REPORT, 0));
        }
    }

    /// A slot's value, sent if it changed, after the slot event if another slot was named last.
    fn slot_value(&mut self, index: usize, code: u16, value: i32, events: &mut Vec<Event>) {
        let slot = &mut self.slots[index];
        let stored = match code {
            ABS_MT_TRACKING_ID => &mut slot.id,
            ABS_MT_POSITION_X => &mut slot.x,
            _ => &mut slot.y,
        };
        if *stored == value {
            return;
        }
        *stored = value;
        if index != self.current {
            self.current = index;
            self.emit(Event::new(EV_ABS, ABS_MT_SLOT, index as i32), events);
        }
        self.emit(Event::new(EV_ABS, code, value), events);
    }

    fn emit(&mut self, event: Event, events: &mut Vec<Event>) {
        self.unsynced = true;
        events.push(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{BTN_TOOL_DOUBLETAP, BTN_TOOL_FINGER, BTN_TOOL_TRIPLETAP};
    use crate::panel::Point;

    fn abs(code: u16, value: i32) -> Event {
        Event::new(EV_ABS, code, value)
    }
    fn key(code: u16, value: i32) -> Event {
        Event::new(EV_KEY, code, value)
    }
    const SYN: Event = Event::new(EV_SYN, SYN_REPORT, 0);

    /// A frame with fingers at panel positions (slot, x, y from the bottom).
    fn frame(fingers: &[(usize, u16, u16)]) -> Frame {
        let mut frame = Frame::default();
        for &(slot, x, y) in fingers {
            frame.fingers[slot] = Some(Point { x, y });
        }
        frame
    }

    fn devices(reports: &Reports) -> Vec<InputDevice> {
        reports.iter().map(|(device, _)| *device).collect()
    }

    #[test]
    fn a_tap_reaches_handwriting_at_once_and_local_gestures_90_ms_later() {
        let mut path = TouchPath::default();
        assert!(path.is_settled());
        let down = path.frame(frame(&[(0, 100, 700)]), Source::Display);
        let expected_down = vec![
            abs(ABS_MT_TRACKING_ID, 0),
            abs(ABS_MT_POSITION_X, 100),
            abs(ABS_MT_POSITION_Y, 100),
            key(BTN_TOUCH, 1),
            key(BTN_TOOL_FINGER, 1),
            abs(ABS_X, 100),
            abs(ABS_Y, 100),
            SYN,
        ];
        assert_eq!(down, [(InputDevice::Handwriting, expected_down.clone())]);
        let up = path.frame(Frame::default(), Source::Display);
        let expected_up =
            vec![abs(ABS_MT_TRACKING_ID, -1), key(BTN_TOUCH, 0), key(BTN_TOOL_FINGER, 0), SYN];
        assert_eq!(up, [(InputDevice::Handwriting, expected_up.clone())]);
        assert!(!path.is_settled());

        // Seven more frames of the look-ahead, then the touch leaves it.
        for _ in 0..7 {
            assert!(path.frame(Frame::default(), Source::Display).is_empty());
        }
        let late = path.frame(Frame::default(), Source::Display);
        assert_eq!(late, [(InputDevice::LocalGestures, expected_down)]);
        let late = path.frame(Frame::default(), Source::Display);
        assert_eq!(late, [(InputDevice::LocalGestures, expected_up)]);
        assert!(path.is_settled());
    }

    #[test]
    fn a_moving_finger_reports_what_changed() {
        let mut path = TouchPath::default();
        path.frame(frame(&[(0, 100, 700)]), Source::Display);
        let moved = path.frame(frame(&[(0, 101, 700)]), Source::Display);
        assert_eq!(moved[0].1, [abs(ABS_MT_POSITION_X, 101), abs(ABS_X, 101), SYN]);
        assert!(path.frame(frame(&[(0, 101, 700)]), Source::Display).is_empty());
    }

    #[test]
    fn three_fingers_within_the_look_ahead_make_a_global_gesture() {
        let mut path = TouchPath::default();
        path.frame(frame(&[(0, 100, 400)]), Source::Display);
        path.frame(frame(&[(0, 100, 400), (1, 200, 400)]), Source::Display);
        let three = frame(&[(0, 100, 400), (1, 200, 400), (2, 300, 400)]);
        let mut seen = Vec::new();
        for _ in 0..20 {
            seen.extend(devices(&path.frame(three, Source::Display)));
        }
        for _ in 0..20 {
            seen.extend(devices(&path.frame(Frame::default(), Source::Display)));
        }
        assert!(seen.contains(&InputDevice::GlobalGestures));
        assert!(!seen.contains(&InputDevice::LocalGestures), "chosen at the touch's start");
        assert!(path.is_settled());

        // A later touch of one finger is local again.
        path.frame(frame(&[(0, 100, 400)]), Source::Display);
        let mut later = Vec::new();
        for _ in 0..LOOKAHEAD {
            later.extend(devices(&path.frame(Frame::default(), Source::Display)));
        }
        assert!(later.contains(&InputDevice::LocalGestures));
    }

    #[test]
    fn the_oldest_contact_is_the_pointer_and_fingers_are_counted() {
        let mut path = TouchPath::default();
        path.frame(frame(&[(1, 100, 700)]), Source::Display);
        let two = path.frame(frame(&[(0, 300, 700), (1, 100, 700)]), Source::Display);
        assert_eq!(
            two[0].1,
            [
                abs(ABS_MT_SLOT, 0),
                abs(ABS_MT_TRACKING_ID, 1),
                abs(ABS_MT_POSITION_X, 300),
                abs(ABS_MT_POSITION_Y, 100),
                key(BTN_TOOL_FINGER, 0),
                key(BTN_TOOL_DOUBLETAP, 1),
                SYN,
            ]
        );
        let three = path.frame(frame(&[(0, 300, 700), (1, 100, 700), (2, 5, 5)]), Source::Display);
        assert!(three[0].1.contains(&key(BTN_TOOL_TRIPLETAP, 1)));
        assert!(
            !three[0].1.iter().any(|event| event.kind == EV_ABS && event.code == ABS_X),
            "slot 1 is still oldest"
        );
    }

    #[test]
    fn tracking_ids_wrap() {
        let mut reporter = Reporter { next_id: 0xffff, ..Reporter::default() };
        let first = reporter.report(&[Some((1, 1)), None, None, None, None]);
        assert!(first.contains(&abs(ABS_MT_TRACKING_ID, 0xffff)));
        reporter.report(&[None; FINGERS]);
        let second = reporter.report(&[Some((1, 1)), None, None, None, None]);
        assert!(second.contains(&abs(ABS_MT_TRACKING_ID, 0)));
    }

    #[test]
    fn a_display_switched_off_reports_no_contacts() {
        let mut path = TouchPath::default();
        path.frame(frame(&[(0, 100, 700)]), Source::Display);
        path.set_enabled(false);
        let off = path.frame(frame(&[(0, 100, 700)]), Source::Display);
        assert!(off[0].1.contains(&abs(ABS_MT_TRACKING_ID, -1)));
    }

    #[test]
    fn a_direct_simulation_reports_handwriting_slot_by_slot() {
        let mut path = TouchPath::default();
        let reports = path.direct(&frame(&[(0, 100, 700), (1, 200, 700)]));
        assert_eq!(devices(&reports), [InputDevice::Handwriting, InputDevice::LocalGestures]);
        let handwriting = &reports[0].1;
        let syns = handwriting.iter().filter(|event| **event == SYN).count();
        assert_eq!(syns, 2, "a report after each slot that changed");
        assert_eq!(
            handwriting[..8],
            [
                abs(ABS_MT_TRACKING_ID, 0),
                abs(ABS_MT_POSITION_X, 100),
                abs(ABS_MT_POSITION_Y, 100),
                key(BTN_TOUCH, 1),
                key(BTN_TOOL_FINGER, 1),
                abs(ABS_X, 100),
                abs(ABS_Y, 100),
                SYN,
            ]
        );
        assert_eq!(reports[1].1.iter().filter(|event| **event == SYN).count(), 1);
        let three = path.direct(&frame(&[(0, 1, 1), (1, 2, 2), (2, 3, 3)]));
        assert_eq!(devices(&three), [InputDevice::Handwriting, InputDevice::GlobalGestures]);
    }

    #[test]
    fn in_simulation_the_display_is_ignored() {
        let mut path = TouchPath::default();
        path.set_simulation(true);
        assert!(path.frame(frame(&[(0, 100, 700)]), Source::Display).is_empty());
        let simulated = path.frame(frame(&[(0, 100, 700)]), Source::Simulation);
        assert_eq!(devices(&simulated), [InputDevice::Handwriting]);
        let direct = path.direct(&Frame::default());
        assert_eq!(devices(&direct), [InputDevice::Handwriting], "the contact is lifted");
    }
}
