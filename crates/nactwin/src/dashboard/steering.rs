//! Steering wheel in screen coordinates. Clockwise turns are positive here, left turns on CAN.

use eframe::egui::{Pos2, Rect, emath::Rot2, pos2};

use super::{art::Artwork, controls::Pointer, raster};
use crate::bsi::{DrivingCommand, MAX_STEERING_DEG};

// Wheel centre and inner grip radius from the cockpit preview, in scene units.
pub(super) const PIVOT: Pos2 = pos2(548., 538.);
const GRIP_RADIUS: f32 = 395.;
// Smooth one 10 Hz vehicle update over roughly one tick.
const RESPONSE_SECONDS: f32 = 0.1;

#[derive(Debug)]
struct Grip {
    direction: f32,
    degrees: f32,
}

#[derive(Debug)]
pub(super) struct Steering {
    wheel: raster::Raster,
    shown: f32,
    grip: Option<Grip>,
    released: bool,
}

impl Steering {
    pub(super) fn new(art: &Artwork) -> Self {
        // Any part of the wheel can sweep over the selector.
        let wheel = raster::render(art.layer(&art.wheel_base), Rect::EVERYTHING, 1.)
            .expect("the embedded wheel has visible paths (tested)");
        Self { wheel, shown: 0., grip: None, released: false }
    }

    pub(super) fn rotation(&self) -> Rot2 {
        Rot2::from_angle(self.shown.to_radians())
    }

    pub(super) fn local(&self, p: Pos2) -> Pos2 {
        PIVOT + self.rotation().inverse() * (p - PIVOT)
    }

    pub(super) fn covers(&self, p: Pos2) -> bool {
        self.wheel.covers(self.local(p))
    }

    pub(super) fn rim(&self, p: Pos2) -> bool {
        p.distance(PIVOT) >= GRIP_RADIUS && self.covers(p)
    }

    pub(super) fn held(&self) -> bool {
        self.grip.is_some()
    }

    pub(super) fn release(&mut self) {
        if self.grip.take().is_some() {
            self.released = true;
        }
    }

    pub(super) fn handle(&mut self, pointer: Pointer, car: f32) {
        match pointer {
            Pointer::Press(p) => {
                // A pinned or still moving drawing need not match the actual road wheels.
                if self.rim(p) {
                    self.grip = Some(Grip { direction: (p - PIVOT).angle(), degrees: -car });
                    self.released = false;
                } else {
                    self.release();
                }
            }
            Pointer::Move(p) if p.is_finite() && p != PIVOT => {
                if let Some(grip) = &mut self.grip {
                    let next = (p - PIVOT).angle();
                    // Wrap each increment, never the wheel's accumulated angle.
                    let delta = eframe::egui::emath::normalized_angle(next - grip.direction);
                    grip.degrees = (grip.degrees + delta.to_degrees())
                        .clamp(-MAX_STEERING_DEG, MAX_STEERING_DEG);
                    grip.direction = next;
                }
            }
            Pointer::Release(_) | Pointer::Cancel => self.release(),
            _ => {}
        }
    }

    /// The hand steers only while held. The car owns its trajectory after release.
    pub(super) fn advance(
        &mut self,
        car: f32,
        follow: bool,
        dt: f32,
    ) -> (Option<DrivingCommand>, bool) {
        let target = match &self.grip {
            Some(grip) => grip.degrees,
            None if follow => -car,
            None => 0.,
        };
        let previous = self.shown;
        self.shown += (target - self.shown) * (1. - (-dt / RESPONSE_SECONDS).exp());
        // Below a tenth of a scene pixel at the rim, finish without further repaints.
        if (target - self.shown).abs() < 0.01 {
            self.shown = target;
        }
        let command = if let Some(grip) = &self.grip {
            Some(DrivingCommand::Steering(Some(-grip.degrees.round() as i16)))
        } else if std::mem::take(&mut self.released) {
            Some(DrivingCommand::Steering(None))
        } else {
            None
        };
        (command, self.shown != previous)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::art::artwork;

    const TOP: Pos2 = pos2(548., 86.);
    const RIGHT: Pos2 = pos2(1000., 538.);
    const BOTTOM: Pos2 = pos2(548., 990.);
    const LEFT: Pos2 = pos2(96., 538.);

    #[test]
    fn clockwise_drag_steers_right_and_release_leaves_the_car_in_control() {
        let mut wheel = Steering::new(artwork());
        wheel.handle(Pointer::Press(TOP), 0.);
        wheel.handle(Pointer::Move(RIGHT), 0.);
        assert_eq!(wheel.advance(0., true, 0.1).0, Some(DrivingCommand::Steering(Some(-90))));
        wheel.handle(Pointer::Release(None), -90.);
        assert_eq!(wheel.advance(-90., true, 1.).0, Some(DrivingCommand::Steering(None)));
        assert_eq!(wheel.advance(-90., true, 1.).0, None);
        assert_eq!(wheel.shown, 90.);
    }

    #[test]
    fn dragging_through_the_angle_wrap_reaches_both_locks() {
        let mut wheel = Steering::new(artwork());
        wheel.handle(Pointer::Press(TOP), 0.);
        for p in [RIGHT, BOTTOM, LEFT, TOP, RIGHT, BOTTOM, LEFT] {
            wheel.handle(Pointer::Move(p), 0.);
        }
        assert_eq!(wheel.advance(0., false, 0.).0, Some(DrivingCommand::Steering(Some(-558))));
        for _ in 0..4 {
            for p in [BOTTOM, RIGHT, TOP, LEFT] {
                wheel.handle(Pointer::Move(p), -558.);
            }
        }
        assert_eq!(wheel.advance(-558., false, 0.).0, Some(DrivingCommand::Steering(Some(558))));
    }

    #[test]
    fn grabbing_the_pinned_wheel_preserves_the_cars_angle() {
        let mut wheel = Steering::new(artwork());
        wheel.handle(Pointer::Press(TOP), 200.);
        assert_eq!(wheel.advance(200., false, 0.1).0, Some(DrivingCommand::Steering(Some(200))));
        assert!((-200.0..0.).contains(&wheel.shown));
        wheel.handle(Pointer::Move(RIGHT), 200.);
        assert_eq!(wheel.advance(200., false, 0.1).0, Some(DrivingCommand::Steering(Some(110))));
        wheel.handle(Pointer::Cancel, 110.);
        assert_eq!(wheel.advance(110., false, 1.).0, Some(DrivingCommand::Steering(None)));
        assert_eq!(wheel.advance(110., false, 1.).0, None);
        assert_eq!(wheel.shown, 0.);
    }

    #[test]
    fn ten_hertz_steering_input_moves_the_picture_on_every_frame_at_sixty_hertz() {
        let mut wheel = Steering::new(artwork());
        for car in [30., 60., 90.] {
            let start = wheel.shown;
            for _ in 0..6 {
                let previous = wheel.shown;
                assert_eq!(wheel.advance(car, true, 1. / 60.), (None, true));
                assert!(wheel.shown < previous && wheel.shown > -car);
            }
            assert!((wheel.shown + car - (start + car) / std::f32::consts::E).abs() < 0.001);
        }
        let previous = wheel.shown;
        assert_eq!(wheel.advance(90., false, 1. / 60.), (None, true));
        assert!(wheel.shown > previous && wheel.shown < 0.);
    }
}
