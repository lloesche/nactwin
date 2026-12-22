//! The column selector. The car owns its position. Only the spring travel on the way into
//! manual mode can move the drawing away from the selected stop.

use std::time::{Duration, Instant};

use eframe::egui::{Pos2, Rect};

use super::art::geometry::{Affine, Outline};
use super::art::{Artwork, Detent, Positions};
use super::controls::Pointer;
use super::raster;
use crate::bsi::GearSelector::{self, Drive, Manual};

#[derive(Debug)]
struct Stop {
    matrix: Affine,
    degrees: f32,
    hit: Outline,
}

/// The five supplied poses and the visible parts of their hit regions, in scene coordinates.
#[derive(Debug)]
pub(super) struct Gate {
    pivot: Pos2,
    stops: [Stop; 5],
    fixed: raster::Raster,
    entry: f32,
    detent: Detent,
}

impl Gate {
    /// Loads the stops and masks the parts hidden by the fixed foreground.
    pub(super) fn new(art: &Artwork) -> Self {
        let drawing = &art.lever;
        let mut bounds = Rect::NOTHING;
        let Positions { p, r, n, d, m } = &drawing.positions;
        let stops = [p, r, n, d, m].map(|pose| {
            for &point in &pose.hit_polygon {
                bounds.extend_with(point.into());
            }
            Stop {
                matrix: Affine::from_array(pose.matrix),
                degrees: pose.degrees,
                hit: Outline::polygon(pose.hit_polygon.iter().copied().map(Pos2::from).collect()),
            }
        });
        // Keep the exact contours of the fixed paddles and column cover.
        let foreground = drawing.hit_exclusions.iter().flat_map(|id| art.layer(id));
        let mask = raster::render(foreground, bounds, 1.0)
            .expect("the embedded foreground overlaps the gear lever (tested)");
        Self {
            pivot: drawing.pivot.into(),
            stops,
            fixed: mask,
            entry: drawing.manual_entry_fraction,
            detent: drawing.manual_detent,
        }
    }

    /// Tests the uncovered stem and tip of the selected stop.
    pub(super) fn hit(&self, gear: GearSelector, pos: Pos2) -> bool {
        pos.y >= 0.0 && self.stops[gear as usize].hit.contains(pos, 0.0) && !self.fixed.covers(pos)
    }

    /// Places the shaft and its gradient together, including spring travel.
    pub(super) fn transform(&self, gear: GearSelector, travel: u8) -> Affine {
        let angle = self.detent.travel_degrees * f32::from(travel) / TRAVEL_STEPS;
        self.stops[gear as usize].matrix.then(&Affine::rotation_around(self.pivot, angle))
    }
}

// Bound the sprite cache while keeping steps below two scene pixels at the tip.
const TRAVEL_STEPS: f32 = 20.0;

/// Pointer capture and hold timer for the selector's manual detent.
#[derive(Default)]
pub(super) struct Lever {
    drag: Option<Drag>,
}

struct Drag {
    origin: f32,
    fraction: f32,
    hold: Option<Instant>,
}

impl Lever {
    /// The spring deflection in discrete drawing steps.
    pub(super) fn travel(&self, gear: GearSelector) -> u8 {
        if gear == Drive
            && let Some(drag) = &self.drag
        {
            // The approved selector interaction specifies a spring response of 1 - exp(-2f).
            return (TRAVEL_STEPS * (1.0 - (-2.0 * drag.fraction).exp())).round() as u8;
        }
        0
    }

    /// Whether the pointer has captured the stem or tip.
    pub(super) fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Returns a requested stop for the car to accept or refuse.
    pub(super) fn handle(
        &mut self,
        gate: &Gate,
        gear: GearSelector,
        event: Pointer,
        now: Instant,
    ) -> Option<GearSelector> {
        let index = gear as usize;
        let angle = |p: Pos2| (p - gate.pivot).angle().to_degrees();
        match event {
            Pointer::Press(p) => {
                self.drag = gate.hit(gear, p).then(|| Drag {
                    origin: angle(p) - gate.stops[index].degrees,
                    fraction: 0.0,
                    hold: None,
                });
            }
            Pointer::Move(p) if p.is_finite() => {
                let drag = self.drag.as_mut()?;
                let degrees = (angle(p) - drag.origin + 180.0).rem_euclid(360.0) - 180.0;
                let drive = gate.stops[Drive as usize].degrees;
                let f = (degrees - drive) / (gate.stops[Manual as usize].degrees - drive);
                // The old gear is still painted on the frame requesting M. Keep the
                // spring deflected until the car actually changes gear.
                drag.fraction = if gear == Manual { 0.0 } else { f.clamp(0.0, gate.entry) };
                if gear != Manual && f > 0.0 && f < gate.entry {
                    if f >= gate.detent.hold_fraction {
                        drag.hold.get_or_insert(now);
                    } else {
                        drag.hold = None;
                    }
                    return Some(Drive);
                }
                drag.hold = None;
                return GearSelector::ALL.into_iter().min_by(|a, b| {
                    let distance =
                        |g: GearSelector| (degrees - gate.stops[g as usize].degrees).abs();
                    distance(*a).total_cmp(&distance(*b))
                });
            }
            Pointer::Release(_) | Pointer::Cancel => self.drag = None,
            _ => {}
        }
        None
    }

    /// The pointer can be stationary when the spring gives way.
    pub(super) fn hold(&mut self, gate: &Gate, now: Instant) -> Option<Duration> {
        let drag = self.drag.as_mut()?;
        let remaining = Duration::from_millis(gate.detent.hold_ms)
            .saturating_sub(now.duration_since(drag.hold?));
        if remaining.is_zero() {
            drag.hold = None;
        }
        Some(remaining)
    }
}

#[cfg(test)]
mod tests {
    use eframe::egui::pos2;

    use super::*;
    use crate::bsi::GearSelector::{Park, Reverse};
    use crate::dashboard::art::artwork;

    #[test]
    fn only_the_exposed_stem_and_tip_of_the_current_gear_can_be_grabbed() {
        let gate = &Gate::new(artwork());
        // Tip and stem reference points from the commissioned drawing.
        for (gear, tip, stem) in [
            (Park, pos2(792., 44.), pos2(713., 186.)),
            (Reverse, pos2(834., 72.), pos2(734., 199.)),
            (GearSelector::Neutral, pos2(879., 113.), pos2(756., 220.)),
            (Drive, pos2(923., 151.), pos2(772., 242.)),
            (Manual, pos2(982., 218.), pos2(787., 277.)),
        ] {
            assert!(gate.hit(gear, tip), "{gear:?} tip");
            assert!(gate.hit(gear, stem), "{gear:?} stem");
        }
        let rim = pos2(755., 110.);
        assert!(gate.stops[Park as usize].hit.contains(rim, 0.0));
        let mut layout = crate::dashboard::controls::Layout::new(artwork(), true);
        assert!(layout.steering.rim(rim));
        let stem = pos2(713., 186.);
        assert!(!layout.steering.covers(stem));
        assert!((1..=36).any(|n| {
            layout.steering.advance(10. * n as f32, true, 1.);
            layout.steering.covers(stem)
        }));
        assert!(!gate.hit(Park, pos2(780., -1.)));
        assert!(!gate.hit(Manual, pos2(792., 44.)));
    }

    fn pull(degrees: f32) -> Pointer {
        let tip = pos2(923., 151.);
        Pointer::Move(Affine::rotation_around(artwork().lever.pivot.into(), degrees).apply(tip))
    }

    #[test]
    fn releasing_or_backing_off_cancels_the_spring_hold() {
        let gate = &Gate::new(artwork());
        let now = Instant::now();
        let mut lever = Lever::default();
        lever.handle(gate, Drive, Pointer::Press(pos2(923., 151.)), now);
        assert_eq!(lever.handle(gate, Drive, pull(14.), now), Some(Drive));
        assert!(lever.travel(Drive) > 0);
        lever.handle(gate, Drive, pull(12.), now);
        assert_eq!(lever.hold(gate, now), None);
        lever.handle(gate, Drive, pull(14.), now);
        lever.handle(gate, Drive, Pointer::Release(None), now);
        assert_eq!(lever.travel(Drive), 0);
        assert_eq!(lever.hold(gate, now), None);
    }

    #[test]
    fn holding_the_lever_releases_the_spring_after_320_ms() {
        let gate = &Gate::new(artwork());
        let now = Instant::now();
        let mut lever = Lever::default();
        lever.handle(gate, Drive, Pointer::Press(pos2(923., 151.)), now);
        lever.handle(gate, Drive, pull(14.), now);
        assert_eq!(
            lever.hold(gate, now + Duration::from_millis(319)),
            Some(Duration::from_millis(1))
        );
        let travel = lever.travel(Drive);
        assert!(travel > 0);
        assert_eq!(lever.hold(gate, now + Duration::from_millis(320)), Some(Duration::ZERO));
        assert_eq!(lever.travel(Drive), travel);
        assert_eq!(lever.travel(Manual), 0);
    }

    #[test]
    fn overtravel_enters_manual_immediately_and_return_uses_the_midpoint() {
        let gate = &Gate::new(artwork());
        let now = Instant::now();
        let mut lever = Lever::default();
        lever.handle(gate, Drive, Pointer::Press(pos2(923., 151.)), now);
        assert_eq!(lever.handle(gate, Drive, pull(18.), now), Some(Manual));
        assert!(lever.travel(Drive) > 0);
        assert_eq!(lever.travel(Manual), 0);
        assert_eq!(lever.handle(gate, Manual, pull(8.), now), Some(Manual));
        assert_eq!(lever.handle(gate, Manual, pull(6.), now), Some(Drive));
    }
}
