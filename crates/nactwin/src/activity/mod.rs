//! The emulated devices' activity, for the status bar's indicator lights: one light per device
//! the running machine has, with a dot each way that glows when data moves and fades after.
//!
//! The counts come from the devices' links and from QEMU (see [`Monitor`]), as running totals;
//! the [`Board`] turns successive totals into what the lights show: whether each way moved
//! lately and at what rate. It is pure: time is passed in. [`lights`] draws it.

pub mod lights;
mod monitor;

use std::time::{Duration, Instant};

pub use monitor::{Monitor, Sources};
pub use nac_link::traffic::Total;

/// How long a dot glows after its count last changed.
pub const GLOW: Duration = Duration::from_millis(400);
/// How often the lights are drawn while a dot fades.
const FADE_FRAME: Duration = Duration::from_millis(50);
/// The span rates are measured over.
const RATE_WINDOW: Duration = Duration::from_secs(1);

/// An emulated device that has a light, in the bar's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Device {
    Nand,
    Emmc,
    Vuc,
    Touch,
    TelematicsBox,
    Console,
}

impl Device {
    /// The light's label.
    pub fn label(self) -> &'static str {
        match self {
            Device::Nand => "NAND",
            Device::Emmc => "eMMC",
            Device::Vuc => "VUC",
            Device::Touch => "Touch",
            Device::TelematicsBox => "ATB",
            Device::Console => "UART",
        }
    }

    /// What the device is, for the light's tooltip.
    pub fn description(self) -> &'static str {
        match self {
            Device::Nand => "NAND flash: UBI with the root filesystem and the unit's state",
            Device::Emmc => "eMMC: the datastore, navigation and phone data",
            Device::Vuc => "VUC link: the vehicle controller's messages",
            Device::Touch => "Touch link: the touchscreen's LVDS back-channel",
            Device::TelematicsBox => "Telematics box: USB, its network and MQTT",
            Device::Console => "Serial console (the debug UART)",
        }
    }

    pub fn is_storage(self) -> bool {
        matches!(self, Device::Nand | Device::Emmc)
    }
}

/// Which way data goes: out of the unit's hardware (read from storage, or sent by the unit over a
/// link) or into it (written, or sent to the unit).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Direction {
    FromUnit,
    ToUnit,
}

impl Direction {
    /// The direction in words, for `device`.
    pub fn words(self, device: Device) -> &'static str {
        match (self, device.is_storage()) {
            (Direction::FromUnit, true) => "read",
            (Direction::ToUnit, true) => "written",
            (Direction::FromUnit, false) => "from the unit",
            (Direction::ToUnit, false) => "to the unit",
        }
    }
}

/// One counted stream of a device at one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    pub device: Device,
    /// The part of the device it counts, e.g. `USB`, where the device has several.
    pub channel: Option<&'static str>,
    pub direction: Direction,
    /// What its messages are, e.g. `packets`; none where it counts bytes only.
    pub unit: Option<&'static str>,
    pub total: Total,
}

/// The lights, from the readings of the devices the machine has.
#[derive(Debug, Default)]
pub struct Board {
    lights: Vec<Light>,
}

/// A device's light: its streams, in the order they were first read.
#[derive(Debug)]
pub struct Light {
    pub device: Device,
    pub streams: Vec<Stream>,
}

/// A stream's state: its latest total, its rate and when it last moved.
#[derive(Debug)]
pub struct Stream {
    pub channel: Option<&'static str>,
    pub direction: Direction,
    pub unit: Option<&'static str>,
    pub total: Total,
    /// Per second, over the last [`RATE_WINDOW`].
    pub rate: Rate,
    /// The total and time the current rate window began with.
    window: (Total, Instant),
    moved: Option<Instant>,
}

/// Messages and bytes per second.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rate {
    pub messages: f64,
    pub bytes: f64,
}

impl Board {
    /// Takes in the latest readings: devices without any lose their light.
    pub fn update(&mut self, readings: &[Reading], now: Instant) {
        self.lights.retain(|light| readings.iter().any(|r| r.device == light.device));
        for light in &mut self.lights {
            light.streams.retain(|stream| readings.iter().any(|r| stream.reads(r)));
        }
        for reading in readings {
            let light = match self.lights.iter().position(|light| light.device == reading.device) {
                Some(index) => &mut self.lights[index],
                None => {
                    let at = self.lights.partition_point(|light| light.device < reading.device);
                    self.lights.insert(at, Light { device: reading.device, streams: Vec::new() });
                    &mut self.lights[at]
                }
            };
            match light.streams.iter_mut().find(|stream| stream.reads(reading)) {
                Some(stream) => stream.update(reading.total, now),
                None => light.streams.push(Stream::new(reading, now)),
            }
        }
    }

    pub fn lights(&self) -> &[Light] {
        &self.lights
    }

    /// When the lights next look different without new readings, counted from `now`: a frame
    /// later while a dot fades, else when a rate window closes whose rate is to change (a rate
    /// shown in a tooltip falls to nothing once the counts stand still). `None` while nothing
    /// will change.
    pub fn next_change(&self, now: Instant) -> Option<Duration> {
        let streams = self.lights.iter().flat_map(|light| &light.streams);
        let fading = streams.clone().filter_map(|stream| stream.glow_left(now)).min();
        let window = streams.filter_map(|stream| stream.window_left(now)).min();
        match fading {
            Some(left) => Some(left.min(FADE_FRAME)),
            None => window,
        }
    }
}

impl Light {
    /// How brightly the dot of `direction` glows at `now`, from 1 (just moved) to 0.
    pub fn glow(&self, direction: Direction, now: Instant) -> f32 {
        self.streams
            .iter()
            .filter(|stream| stream.direction == direction)
            .filter_map(|stream| stream.glow_left(now))
            .map(|left| left.as_secs_f32() / GLOW.as_secs_f32())
            .fold(0.0, f32::max)
    }
}

impl Stream {
    fn new(reading: &Reading, now: Instant) -> Self {
        Stream {
            channel: reading.channel,
            direction: reading.direction,
            unit: reading.unit,
            total: reading.total,
            rate: Rate::default(),
            window: (reading.total, now),
            // What was counted before the light came up is old news.
            moved: None,
        }
    }

    /// How long the stream's glow lasts from `now`, while it glows.
    fn glow_left(&self, now: Instant) -> Option<Duration> {
        let left = (self.moved? + GLOW).saturating_duration_since(now);
        (!left.is_zero()).then_some(left)
    }

    /// How long until the rate window closes, from `now`, if the rate is to change then: it
    /// isn't nothing, or the window has counts.
    fn window_left(&self, now: Instant) -> Option<Duration> {
        let (start, began) = self.window;
        let changes = self.rate != Rate::default() || self.total != start;
        changes.then(|| (began + RATE_WINDOW).saturating_duration_since(now))
    }

    fn reads(&self, reading: &Reading) -> bool {
        self.channel == reading.channel && self.direction == reading.direction
    }

    fn update(&mut self, total: Total, now: Instant) {
        if total.messages < self.total.messages || total.bytes < self.total.bytes {
            // Counted afresh (a new connection's counter): a new start, not activity.
            *self =
                Stream { total, rate: Rate::default(), window: (total, now), moved: None, ..*self };
            return;
        }
        if total != self.total {
            self.moved = Some(now);
            self.total = total;
        }
        let (start, began) = self.window;
        let elapsed = now.saturating_duration_since(began);
        if elapsed >= RATE_WINDOW {
            let seconds = elapsed.as_secs_f64();
            self.rate = Rate {
                messages: (total.messages - start.messages) as f64 / seconds,
                bytes: (total.bytes - start.bytes) as f64 / seconds,
            };
            self.window = (total, now);
        }
    }
}

/// A byte count in short words: `512 B`, `3.4 kB`, `12 MB`.
pub fn bytes(count: f64) -> String {
    const UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let mut value = count;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    match unit {
        0 => format!("{value:.0} {}", UNITS[0]),
        _ if value < 10.0 => format!("{value:.1} {}", UNITS[unit]),
        _ => format!("{value:.0} {}", UNITS[unit]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(device: Device, direction: Direction, messages: u64, bytes: u64) -> Reading {
        Reading {
            device,
            channel: None,
            direction,
            unit: Some("ops"),
            total: Total { messages, bytes },
        }
    }

    #[test]
    fn a_light_glows_when_its_count_moves_and_fades() {
        let start = Instant::now();
        let mut board = Board::default();
        board.update(&[reading(Device::Nand, Direction::ToUnit, 5, 500)], start);
        let light = &board.lights()[0];
        assert_eq!(light.glow(Direction::ToUnit, start), 0.0, "counts from before are old news");
        assert_eq!(board.next_change(start), None, "nothing to show");

        let moved = start + Duration::from_millis(100);
        board.update(&[reading(Device::Nand, Direction::ToUnit, 6, 600)], moved);
        let light = &board.lights()[0];
        assert_eq!(light.glow(Direction::ToUnit, moved), 1.0);
        assert_eq!(light.glow(Direction::FromUnit, moved), 0.0, "each way on its own");
        assert!((light.glow(Direction::ToUnit, moved + GLOW / 2) - 0.5).abs() < 1e-3);
        assert_eq!(board.next_change(moved + GLOW / 2), Some(FADE_FRAME), "fading");
        assert_eq!(board.next_change(moved + GLOW - FADE_FRAME / 2), Some(FADE_FRAME / 2));
        assert_eq!(light.glow(Direction::ToUnit, moved + GLOW), 0.0);
    }

    #[test]
    fn rates_are_measured_over_a_window() {
        let start = Instant::now();
        let mut board = Board::default();
        board.update(&[reading(Device::Vuc, Direction::FromUnit, 0, 0)], start);
        let half = start + RATE_WINDOW / 2;
        board.update(&[reading(Device::Vuc, Direction::FromUnit, 10, 1000)], half);
        assert_eq!(board.lights()[0].streams[0].rate, Rate::default(), "not a full window yet");

        let end = start + RATE_WINDOW * 2;
        board.update(&[reading(Device::Vuc, Direction::FromUnit, 40, 4000)], end);
        let stream = &board.lights()[0].streams[0];
        assert_eq!(stream.rate, Rate { messages: 20.0, bytes: 2000.0 });
        assert_eq!(stream.total, Total { messages: 40, bytes: 4000 });

        // The counts stand still, as under a tooltip held still: the board asks for a frame
        // when the window closes, and that frame shows the rate falling to nothing; then it
        // asks for none.
        let still = [reading(Device::Vuc, Direction::FromUnit, 40, 4000)];
        let faded = end + GLOW;
        assert_eq!(board.next_change(faded), Some(RATE_WINDOW - GLOW));
        let closing = faded + (RATE_WINDOW - GLOW);
        board.update(&still, closing);
        assert_eq!(board.lights()[0].streams[0].rate, Rate::default());
        assert_eq!(board.next_change(closing), None);
    }

    #[test]
    fn a_counter_counted_afresh_is_not_activity() {
        let start = Instant::now();
        let mut board = Board::default();
        board.update(&[reading(Device::Touch, Direction::ToUnit, 50, 900)], start);
        let later = start + RATE_WINDOW * 3;
        board.update(&[reading(Device::Touch, Direction::ToUnit, 1, 10)], later);
        let light = &board.lights()[0];
        assert_eq!(light.glow(Direction::ToUnit, later), 0.0);
        assert_eq!(light.streams[0].total, Total { messages: 1, bytes: 10 });
        assert_eq!(light.streams[0].rate, Rate::default());
    }

    #[test]
    fn the_board_shows_the_devices_read_in_order() {
        let now = Instant::now();
        let mut board = Board::default();
        let atb = |channel, direction| Reading {
            channel: Some(channel),
            ..reading(Device::TelematicsBox, direction, 0, 0)
        };
        board.update(
            &[
                atb("USB", Direction::FromUnit),
                reading(Device::Emmc, Direction::FromUnit, 0, 0),
                atb("MQTT", Direction::ToUnit),
                reading(Device::Nand, Direction::FromUnit, 0, 0),
            ],
            now,
        );
        let devices: Vec<Device> = board.lights().iter().map(|light| light.device).collect();
        assert_eq!(devices, [Device::Nand, Device::Emmc, Device::TelematicsBox]);
        assert_eq!(board.lights()[2].streams.len(), 2);

        // The machine is gone, but for its telematics box's USB.
        board.update(&[atb("USB", Direction::FromUnit)], now);
        assert_eq!(board.lights().len(), 1);
        assert_eq!(board.lights()[0].streams[0].channel, Some("USB"));
        assert_eq!(board.lights()[0].streams.len(), 1);
    }

    #[test]
    fn byte_counts_read_short() {
        assert_eq!(bytes(0.0), "0 B");
        assert_eq!(bytes(999.0), "999 B");
        assert_eq!(bytes(3400.0), "3.4 kB");
        assert_eq!(bytes(12_000_000.0), "12 MB");
    }
}
