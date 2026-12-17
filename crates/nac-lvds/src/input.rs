//! The input devices the driver registers, as Linux's input layer describes them.
//!
//! `lvds_ts.ko` registers three devices with identical capabilities, told apart by name
//! (udev links them by name, see the firmware's `60-persistent-touchscreen.rules`): each with
//! `input_mt_init_slots(dev, 5, INPUT_MT_POINTER | INPUT_MT_DROP_UNUSED)` and
//! `ABS_MT_POSITION_X`/`_Y` of `0..=799`, no `phys`, and an all-zero id. The input-mt core adds
//! the slot axes, `BTN_TOUCH`, the finger-count tools, `ABS_X`/`ABS_Y` and
//! `INPUT_PROP_POINTER`; [`CAPABILITIES`] lists the result.

use crate::panel::UNITS;

/// Event types.
pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_ABS: u16 = 0x03;

pub const SYN_REPORT: u16 = 0;

/// Keys.
pub const BTN_TOOL_FINGER: u16 = 0x145;
pub const BTN_TOOL_QUINTTAP: u16 = 0x148;
pub const BTN_TOUCH: u16 = 0x14a;
pub const BTN_TOOL_DOUBLETAP: u16 = 0x14d;
pub const BTN_TOOL_TRIPLETAP: u16 = 0x14e;
pub const BTN_TOOL_QUADTAP: u16 = 0x14f;

/// Absolute axes.
pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const ABS_MT_SLOT: u16 = 0x2f;
pub const ABS_MT_POSITION_X: u16 = 0x35;
pub const ABS_MT_POSITION_Y: u16 = 0x36;
pub const ABS_MT_TRACKING_ID: u16 = 0x39;

/// Device properties.
pub const INPUT_PROP_POINTER: u16 = 0x00;

/// The largest tracking id; ids count up from 0 and wrap (`TRKID_MAX`).
pub const TRACKING_ID_MAX: u16 = 0xffff;

/// The finger-count tools, by number of fingers (1 to 5).
pub const FINGER_TOOLS: [u16; 5] =
    [BTN_TOOL_FINGER, BTN_TOOL_DOUBLETAP, BTN_TOOL_TRIPLETAP, BTN_TOOL_QUADTAP, BTN_TOOL_QUINTTAP];

/// An event as a client of the device reads it (without its time).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

impl Event {
    pub const fn new(kind: u16, code: u16, value: i32) -> Self {
        Self { kind, code, value }
    }
}

/// An absolute axis: its code and range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Axis {
    pub code: u16,
    pub min: i32,
    pub max: i32,
}

/// What a device can report.
#[derive(Debug, PartialEq, Eq)]
pub struct Capabilities {
    pub events: &'static [u16],
    pub keys: &'static [u16],
    pub axes: &'static [Axis],
    pub properties: &'static [u16],
}

const POSITION_MAX: i32 = UNITS as i32 - 1;

/// The capabilities of each of the driver's devices.
pub const CAPABILITIES: Capabilities = Capabilities {
    events: &[EV_SYN, EV_KEY, EV_ABS],
    keys: &[
        BTN_TOUCH,
        BTN_TOOL_FINGER,
        BTN_TOOL_DOUBLETAP,
        BTN_TOOL_TRIPLETAP,
        BTN_TOOL_QUADTAP,
        BTN_TOOL_QUINTTAP,
    ],
    axes: &[
        Axis { code: ABS_X, min: 0, max: POSITION_MAX },
        Axis { code: ABS_Y, min: 0, max: POSITION_MAX },
        Axis { code: ABS_MT_SLOT, min: 0, max: crate::panel::FINGERS as i32 - 1 },
        Axis { code: ABS_MT_POSITION_X, min: 0, max: POSITION_MAX },
        Axis { code: ABS_MT_POSITION_Y, min: 0, max: POSITION_MAX },
        Axis { code: ABS_MT_TRACKING_ID, min: 0, max: TRACKING_ID_MAX as i32 },
    ],
    properties: &[INPUT_PROP_POINTER],
};

/// The driver's three input devices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InputDevice {
    /// Touches of one or two fingers, delayed: the compositor's seat 1, the HMI's input.
    LocalGestures,
    /// Touches of three fingers or more, delayed: read by the HMI's internal application.
    GlobalGestures,
    /// Every touch at once: the compositor's seat 2 (phone projection).
    Handwriting,
}

impl InputDevice {
    pub const ALL: [InputDevice; 3] =
        [InputDevice::LocalGestures, InputDevice::GlobalGestures, InputDevice::Handwriting];

    /// The device's name, by which the firmware finds it.
    pub fn name(self) -> &'static str {
        match self {
            InputDevice::LocalGestures => "Continental Local Gestures",
            InputDevice::GlobalGestures => "Continental Global Gestures",
            InputDevice::Handwriting => "Continental Handwriting",
        }
    }

    /// The link udev gives the device's event node, below `/dev`.
    pub fn link(self) -> &'static str {
        match self {
            InputDevice::LocalGestures => "input/localgestures0",
            InputDevice::GlobalGestures => "input/globalgestures0",
            InputDevice::Handwriting => "input/handwriting0",
        }
    }
}
