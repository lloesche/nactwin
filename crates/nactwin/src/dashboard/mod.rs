//! The cockpit, drawn: panoramic cluster, vents, centre console with the touchscreen and its
//! keys, and the steering wheel (see `docs/dashboard.md`).
//!
//! Everything is laid out on a fixed design canvas ([`Canvas`]) that is scaled to the window, so
//! the cockpit keeps its proportions at any size. The proportions of the centre stack (cluster,
//! vents, console) follow photos of the car taken square-on; the steering wheel sits to the left
//! of it, as seen from the driver's seat.

mod cluster;
mod console;
mod controls;
mod dash;
mod icons;
mod knob;
mod paint;
mod start_stop;
mod theme;
mod touchscreen;
mod vents;
mod wheel;

use eframe::egui::{Pos2, Rect, TextureId, Ui, Vec2, vec2};

use crate::events::{InputEvent, InputSender, Key, KeyAction, PanelKey};

/// The design canvas: all cockpit coordinates are in these units.
#[derive(Clone, Copy, Debug)]
pub struct Canvas {
    origin: Pos2,
    scale: f32,
}

impl Canvas {
    pub const SIZE: Vec2 = vec2(1600.0, 900.0);

    /// The largest canvas that fits `available`, centred.
    pub fn fit(available: Rect) -> Self {
        let scale = (available.width() / Self::SIZE.x).min(available.height() / Self::SIZE.y);
        let origin = available.center() - Self::SIZE * scale / 2.0;
        Canvas { origin, scale }
    }

    pub fn pos(&self, x: f32, y: f32) -> Pos2 {
        self.origin + vec2(x, y) * self.scale
    }

    pub fn rect(&self, x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_min_size(self.pos(x, y), vec2(w, h) * self.scale)
    }

    pub fn len(&self, v: f32) -> f32 {
        v * self.scale
    }

    pub fn bounds(&self) -> Rect {
        self.rect(0.0, 0.0, Self::SIZE.x, Self::SIZE.y)
    }
}

// The layout's anchors and the seams where neighbouring parts meet; each part lays itself out
// from these.

/// The car's centre line on the canvas: the cluster, the vents, the touchscreen and the console
/// are centred on it.
const AXIS: f32 = 1045.0;
/// The vent band's top (the cluster's hood ends just above) and bottom (the upper dash below).
const VENTS_TOP: f32 = 343.0;
const VENTS_BOTTOM: f32 = 505.0;
/// The console face's top edge (the chrome strip across the dash) and its lower trim, where
/// the lower dash begins.
const CONSOLE_TOP: f32 = 512.0;
const CONSOLE_BOTTOM: f32 = 840.0;
/// The console's slanted passenger-side edge: where it would meet the top edge, and its run per
/// unit of height (it leans towards the driver going down).
const PASSENGER_CORNER_X: f32 = AXIS + 530.0;
const PASSENGER_RUN: f32 = -0.4167;

/// The console's passenger-side edge at height `y`.
fn passenger_edge_x(y: f32) -> f32 {
    PASSENGER_CORNER_X + PASSENGER_RUN * (y - CONSOLE_TOP)
}

/// A box in design units, given by its centre and size.
#[derive(Clone, Copy, Debug, PartialEq)]
struct CentredBox {
    cx: f32,
    cy: f32,
    w: f32,
    h: f32,
}

impl CentredBox {
    const fn new(cx: f32, cy: f32, w: f32, h: f32) -> Self {
        CentredBox { cx, cy, w, h }
    }
}

/// A picture from the head unit, already uploaded as a texture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Video {
    pub texture: TextureId,
    /// Size in pixels.
    pub size: Vec2,
    /// False while the picture is stale (the display connection is down).
    pub live: bool,
}

/// What the cockpit's screens show this frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Displays {
    /// The head unit's first output; `None` while the unit is off or hasn't switched the output
    /// on, which leaves the panel dark.
    pub touchscreen: Option<Video>,
    /// The head unit's second output, for the cluster's map area.
    pub cluster_map: Option<Video>,
}

/// The vehicle as far as the dashboard simulates it.
#[derive(Clone, Debug, PartialEq)]
pub struct Vehicle {
    pub ignition: bool,
    pub hazard: bool,
    pub speed_kmh: f32,
    pub gear: Gear,
    pub outside_temp_c: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gear {
    Park,
    Reverse,
    Neutral,
    Drive,
}

impl Default for Vehicle {
    fn default() -> Self {
        Vehicle {
            ignition: false,
            hazard: false,
            speed_kmh: 0.0,
            gear: Gear::Park,
            outside_temp_c: 18.0,
        }
    }
}

impl Vehicle {
    /// Reacts to the controls the vehicle owns.
    pub fn apply(&mut self, event: &InputEvent) {
        if let InputEvent::Key { key: Key::Panel(key), action: KeyAction::Press } = event {
            match key {
                PanelKey::StartStop => self.ignition = !self.ignition,
                PanelKey::Hazard => self.hazard = !self.hazard,
                _ => {}
            }
        }
    }
}

/// The cockpit and its interaction state.
#[derive(Debug, Default)]
pub struct Dashboard {
    pub vehicle: Vehicle,
    controls: controls::ControlState,
    touch: touchscreen::TouchState,
}

impl Dashboard {
    /// Draws the cockpit into `rect` and reports control input to `input`.
    pub fn show(&mut self, ui: &mut Ui, rect: Rect, displays: &Displays, input: &InputSender) {
        let canvas = Canvas::fit(rect);
        let painter = ui.painter_at(rect);
        let time = ui.input(|i| i.time);
        let frame = Frame { ui, painter: &painter, canvas, time, input };

        // Back to front: the wheel covers the console's far end, as it does from the driver's seat.
        dash::draw(&frame, rect);
        cluster::draw(&frame, &self.vehicle, displays.cluster_map.as_ref());
        vents::draw(&frame, &mut self.controls, &self.vehicle);
        console::draw(&frame, &mut self.controls);
        start_stop::draw(&frame, &mut self.controls);
        knob::draw(&frame, &mut self.controls);
        touchscreen::draw(&frame, &mut self.touch, displays.touchscreen.as_ref());
        wheel::draw(&frame, &mut self.controls);

        if self.vehicle.hazard {
            // Keep the blinking going.
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
}

/// What every part needs to draw itself.
struct Frame<'a> {
    ui: &'a Ui,
    painter: &'a eframe::egui::Painter,
    canvas: Canvas,
    /// Seconds since start, for animation.
    time: f64,
    input: &'a InputSender,
}

impl Frame<'_> {
    fn pos(&self, x: f32, y: f32) -> Pos2 {
        self.canvas.pos(x, y)
    }

    fn rect(&self, x: f32, y: f32, w: f32, h: f32) -> Rect {
        self.canvas.rect(x, y, w, h)
    }

    fn len(&self, v: f32) -> f32 {
        self.canvas.len(v)
    }

    /// A rect centred on a design point.
    fn centered(&self, x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_center_size(self.pos(x, y), vec2(w, h) * self.canvas.scale)
    }

    fn boxed(&self, b: CentredBox) -> Rect {
        self.centered(b.cx, b.cy, b.w, b.h)
    }

    /// Design points to screen points.
    fn points(&self, points: &[(f32, f32)]) -> Vec<Pos2> {
        points.iter().map(|&(x, y)| self.pos(x, y)).collect()
    }

    /// On for half of each blink period.
    fn blink(&self) -> bool {
        self.time.rem_euclid(0.8) < 0.4
    }
}

/// Converts a pointer position on a picture of `picture` (screen rect) to pixel coordinates of
/// an output of `size` pixels, clamped to the output.
pub fn to_output(picture: Rect, size: Vec2, pointer: Pos2) -> (u16, u16) {
    let rel = (pointer - picture.min) / picture.size();
    let x = (rel.x * size.x).clamp(0.0, size.x - 1.0);
    let y = (rel.y * size.y).clamp(0.0, size.y - 1.0);
    (x as u16, y as u16)
}

/// The largest rect of `aspect` (width / height) inside `rect`, centred.
pub fn letterbox(rect: Rect, aspect: f32) -> Rect {
    let size = if rect.width() / rect.height() > aspect {
        vec2(rect.height() * aspect, rect.height())
    } else {
        vec2(rect.width(), rect.width() / aspect)
    };
    Rect::from_center_size(rect.center(), size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::pos2;

    #[test]
    fn canvas_fits_and_centres() {
        let canvas = Canvas::fit(Rect::from_min_size(pos2(0.0, 0.0), vec2(3200.0, 1000.0)));
        let bounds = canvas.bounds();
        assert!((bounds.height() - 1000.0).abs() < 1e-3);
        assert!((bounds.center().x - 1600.0).abs() < 1e-3);
        assert!((canvas.len(900.0) - 1000.0).abs() < 1e-3);
    }

    #[test]
    fn pointer_to_output_pixels() {
        let picture = Rect::from_min_size(pos2(100.0, 50.0), vec2(400.0, 240.0));
        let size = vec2(800.0, 480.0);
        assert_eq!(to_output(picture, size, pos2(100.0, 50.0)), (0, 0));
        assert_eq!(to_output(picture, size, pos2(300.0, 170.0)), (400, 240));
        assert_eq!(to_output(picture, size, pos2(900.0, 900.0)), (799, 479));
    }

    #[test]
    fn letterboxing() {
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 480.0));
        assert_eq!(letterbox(rect, 800.0 / 480.0).width(), 800.0);
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 480.0));
        assert_eq!(letterbox(rect, 2.0).height(), 200.0);
    }

    #[test]
    fn vehicle_keys() {
        let mut vehicle = Vehicle::default();
        let press = |key| InputEvent::Key { key: Key::Panel(key), action: KeyAction::Press };
        assert!(!vehicle.ignition, "the car starts switched off");
        vehicle.apply(&press(PanelKey::StartStop));
        assert!(vehicle.ignition);
        vehicle.apply(&press(PanelKey::Hazard));
        assert!(vehicle.hazard);
        vehicle.apply(&press(PanelKey::Media));
        vehicle.apply(&InputEvent::Key {
            key: Key::Panel(PanelKey::Hazard),
            action: KeyAction::Release,
        });
        assert!(vehicle.hazard);
    }
}
