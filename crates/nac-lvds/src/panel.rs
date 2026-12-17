//! The touchscreen's touch panel, as the display reports it over the LVDS back-channel.
//!
//! The display scans its panel every [`SCAN_PERIOD`] and sends the result to the head unit as
//! an *Info_Tactile* frame: up to [`FINGERS`] contacts, each in a fixed finger slot for as long
//! as it touches, with 12-bit coordinates in an 800 × 800 space spanning the whole panel, `y`
//! counted from the bottom edge. 800 and 4095 mark a coordinate as invalid.
//!
//! [`Panel`] stands in for the panel: the host says where fingers are, in the touchscreen's
//! output pixels, and each [`scan`](Panel::scan) yields the frame the display would send.

use std::time::Duration;

/// The touchscreen's output, in pixels.
pub const OUTPUT_WIDTH: u16 = 800;
pub const OUTPUT_HEIGHT: u16 = 480;

/// The panel's coordinate range on both axes: `0..UNITS`.
pub const UNITS: u16 = 800;

/// Contacts a frame carries.
pub const FINGERS: usize = 5;

/// How often the display sends a frame: the driver's message schedule gives Info_Tactile ten
/// of its twenty 5 ms slots.
pub const SCAN_PERIOD: Duration = Duration::from_millis(10);

/// A contact as the display reports it: `x` from the left, `y` from the bottom, both
/// `0..UNITS`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Point {
    pub x: u16,
    pub y: u16,
}

/// One frame from the display: the contact in each finger slot, if any.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    pub fingers: [Option<Point>; FINGERS],
}

impl Frame {
    /// The number of fingers touching.
    pub fn count(&self) -> usize {
        self.fingers.iter().flatten().count()
    }
}

/// A finger on the touchscreen, in output pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Finger {
    /// The finger's slot, `0..FINGERS`.
    pub slot: usize,
    pub x: u16,
    pub y: u16,
}

/// The panel: where the fingers are now, and which touched since the last scan.
#[derive(Clone, Debug, Default)]
pub struct Panel {
    now: [Option<Point>; FINGERS],
    /// Fingers seen since the last scan, at their last position: a tap between two scans is
    /// still reported once.
    seen: [Option<Point>; FINGERS],
}

impl Panel {
    /// The fingers touching now; slots not named are lifted. Touches outside the output or in
    /// an unknown slot are ignored (the host's protocol rules them out).
    pub fn set(&mut self, fingers: &[Finger]) {
        self.now = [None; FINGERS];
        for finger in fingers {
            if finger.slot < FINGERS && finger.x < OUTPUT_WIDTH && finger.y < OUTPUT_HEIGHT {
                let point = to_panel(finger.x, finger.y);
                self.now[finger.slot] = Some(point);
                self.seen[finger.slot] = Some(point);
            }
        }
    }

    /// The number of fingers touching now.
    pub fn fingers(&self) -> usize {
        self.now.iter().flatten().count()
    }

    /// The frame the display sends now.
    pub fn scan(&mut self) -> Frame {
        let mut frame = Frame { fingers: self.now };
        for (finger, seen) in frame.fingers.iter_mut().zip(std::mem::take(&mut self.seen)) {
            *finger = finger.or(seen);
        }
        frame
    }

    /// No finger touches, and none did since the last scan.
    pub fn is_untouched(&self) -> bool {
        self.now.iter().chain(&self.seen).all(Option::is_none)
    }
}

/// The panel position of the output pixel (`x`, `y`), `y` counted from the bottom.
///
/// The driver reports `x` and `800 - y`; the compositor maps the devices' range `0..=799` onto
/// the output's pixels as `v · (size - 1) / 799`. The panel reports each pixel at the first
/// value that lands on it, so every pixel is reached, and keeps the reported `y` at 1 or more:
/// a `y` of 800 from the panel marks an invalid coordinate.
fn to_panel(x: u16, y: u16) -> Point {
    let position = |pixel: u16, size: u16| {
        let (span, last) = (u32::from(UNITS) - 1, u32::from(size) - 1);
        let value = (u32::from(pixel) * span).div_ceil(last);
        u16::try_from(value).expect("within the span")
    };
    Point { x: position(x, OUTPUT_WIDTH), y: UNITS - position(y, OUTPUT_HEIGHT).max(1) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pixel the compositor puts a reported position at (`input-transform` of the
    /// touchscreen's output: `v · (size - 1) / 799`, as a 24.8 fixed-point number).
    fn compositor_pixel(value: i32, size: u16) -> i32 {
        let fixed = (f64::from(value) * f64::from(size - 1) / 799.0 * 256.0).round() as i32;
        fixed.div_euclid(256)
    }

    #[test]
    fn every_pixel_comes_back_from_the_driver_and_the_compositor() {
        for x in 0..OUTPUT_WIDTH {
            for y in 0..OUTPUT_HEIGHT {
                let point = to_panel(x, y);
                assert!(point.x < UNITS && point.y < UNITS, "a valid coordinate for {x},{y}");
                // What the driver reports.
                let (reported_x, reported_y) = (i32::from(point.x), 800 - i32::from(point.y));
                assert!((0..=799).contains(&reported_x) && (0..=799).contains(&reported_y));
                assert_eq!(
                    (
                        compositor_pixel(reported_x, OUTPUT_WIDTH),
                        compositor_pixel(reported_y, OUTPUT_HEIGHT)
                    ),
                    (i32::from(x), i32::from(y))
                );
            }
        }
    }

    #[test]
    fn a_scan_reports_the_fingers_touching() {
        let mut panel = Panel::default();
        assert!(panel.is_untouched());
        panel.set(&[Finger { slot: 1, x: 400, y: 240 }]);
        let expected = Frame { fingers: [None, Some(to_panel(400, 240)), None, None, None] };
        assert_eq!(panel.scan(), expected);
        assert_eq!(panel.scan(), expected, "still touching");
        panel.set(&[]);
        assert!(panel.is_untouched());
        assert_eq!(panel.scan(), Frame::default());
    }

    #[test]
    fn a_tap_between_two_scans_is_reported_once() {
        let mut panel = Panel::default();
        panel.set(&[Finger { slot: 0, x: 10, y: 10 }]);
        panel.set(&[Finger { slot: 0, x: 12, y: 10 }]);
        panel.set(&[]);
        assert!(!panel.is_untouched());
        assert_eq!(panel.scan().fingers[0], Some(to_panel(12, 10)));
        assert_eq!(panel.scan(), Frame::default());
        assert!(panel.is_untouched());
    }

    #[test]
    fn touches_off_the_panel_are_ignored() {
        let mut panel = Panel::default();
        panel.set(&[
            Finger { slot: 5, x: 1, y: 1 },
            Finger { slot: 0, x: 800, y: 1 },
            Finger { slot: 1, x: 1, y: 480 },
        ]);
        assert!(panel.is_untouched());
    }
}
