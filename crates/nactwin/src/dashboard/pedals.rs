//! Retained pedal pressure and the brake's soft stop before release.
//! Only a drag remembers travel beyond the creep point.

use super::{
    Dashboard, Fit, SpriteKey,
    art::{self, Artwork, Pedal},
    controls::Pointer,
};
use eframe::egui::{Color32, Mesh, Painter, Pos2, Rect, epaint::Vertex, pos2, vec2};

// Preview.html tightens the shadow and darkens the rubber under pressure.
const SHADOW_REST: eframe::egui::Vec2 = vec2(3., 15.);
const SHADOW_PRESSED: eframe::egui::Vec2 = vec2(1., 5.);
const SHADOW_ALPHA: u8 = 187;
const DIMMING: f32 = 0.16;
// The top of the footwell fades under the steering column in the integration guide.
const ARM_FADE: f32 = 0.15;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Foot {
    Brake,
    Accelerator,
}

impl Foot {
    fn pedal(self, art: &Artwork) -> &Pedal {
        match self {
            Self::Brake => &art.pedals.brake,
            Self::Accelerator => &art.pedals.accelerator,
        }
    }

    pub(super) fn hit(art: &Artwork, p: Pos2) -> Option<Self> {
        if art::rect(art.lid.open_hit).contains(p) {
            return None;
        }
        [Self::Brake, Self::Accelerator]
            .into_iter()
            .find(|f| art::rect(f.pedal(art).hit).contains(p))
    }
}

struct Drag {
    foot: Foot,
    last_y: f32,
    travel: f32,
    down_range: f32,
}

#[derive(Default)]
pub(super) struct Pedals {
    pub exposed: bool,
    held: Option<(Foot, f32)>,
    drag: Option<Drag>,
}

impl Pedal {
    fn distance(&self, pressure: f32) -> f32 {
        let delta = pressure - self.initial_press;
        if delta < 0. && self.soft_range_height > 0. {
            delta * self.soft_range_height / (self.initial_press - self.minimum_held)
        } else {
            delta * self.full_range_height / 100.
        }
    }

    fn release_distance(&self) -> f32 {
        self.distance(self.minimum_held) - self.dead_zone_height
    }

    fn pressure(&self, travel: f32) -> f32 {
        // The inverse of a compressed drag can land one float above the release stop.
        if travel <= self.release_distance() + f32::EPSILON {
            return 0.;
        }
        let rate = if travel < 0. && self.soft_range_height > 0. {
            (self.initial_press - self.minimum_held) / self.soft_range_height
        } else {
            100. / self.full_range_height
        };
        (self.initial_press + travel * rate).clamp(self.minimum_held, 100.)
    }

    fn depth(&self, pressure: f32) -> f32 {
        if pressure == 0. {
            return 0.;
        }
        self.creep_depth
            + (1. - self.creep_depth) * (pressure - self.minimum_held) / (100. - self.minimum_held)
    }
}

impl Pedals {
    /// Start each frame with the pressure the car accepted, never an unpowered press
    /// or the automatic driver's output. Later events in this frame see earlier requests.
    pub(super) fn begin_frame(&mut self, vehicle: &super::Bsi, exposed: bool) {
        self.exposed = exposed;
        if !self.exposed {
            self.drag = None;
        }
        self.held = vehicle.dynamics().user_pedals().map(|(gas, brake)| {
            if brake > 0. { (Foot::Brake, brake) } else { (Foot::Accelerator, gas) }
        });
    }

    fn pressures(&self) -> (f32, f32) {
        match self.held {
            Some((Foot::Brake, p)) => (p, 0.),
            Some((Foot::Accelerator, p)) => (0., p),
            None => (0., 0.),
        }
    }

    pub(super) fn release(&mut self) {
        self.drag = None;
    }

    pub(super) fn handle(
        &mut self,
        art: &Artwork,
        pointer: Pointer,
        bottom: f32,
    ) -> Option<super::DrivingCommand> {
        let height = art.footwell.height();
        match pointer {
            Pointer::Press(p) => {
                if !self.exposed {
                    return None;
                }
                let foot = Foot::hit(art, p)?;
                let pedal = foot.pedal(art);
                let pressure = match self.held {
                    Some((previous, pressure)) if previous == foot => pressure,
                    _ => pedal.initial_press,
                };
                let travel = pedal.distance(pressure);
                // Leave enough downward travel to release even when grabbed near the window edge.
                let down_range =
                    height.min((bottom - p.y).max(1.) / (travel - pedal.release_distance()));
                self.drag = Some(Drag { foot, travel, down_range, last_y: p.y });
                self.held = Some((foot, pressure));
            }
            Pointer::Move(p) => {
                let drag = self.drag.as_mut()?;
                let delta = drag.last_y - p.y;
                if delta == 0. {
                    return None;
                }
                drag.last_y = p.y;
                let pedal = drag.foot.pedal(art);
                let range = if delta < 0. { drag.down_range } else { height };
                drag.travel = (drag.travel + delta / range)
                    .clamp(pedal.release_distance(), pedal.distance(100.));
                let pressure = pedal.pressure(drag.travel);
                let held = (pressure > 0.).then_some((drag.foot, pressure));
                if pressure == 0. && drag.foot == Foot::Brake {
                    self.drag = None;
                }
                if self.held == held {
                    return None;
                }
                self.held = held;
            }
            Pointer::Release(_) | Pointer::Cancel => {
                self.release();
                return None;
            }
            Pointer::Wheel { .. } => return None,
        }
        let (brake, gas) = self.pressures();
        Some(super::DrivingCommand::Pedals { gas, brake })
    }
}

/// A speed limiter changes engine demand without lifting the driver's foot.
pub(super) fn positions(vehicle: &super::Bsi) -> (f32, f32) {
    let car = vehicle.dynamics();
    car.user_pedals().unwrap_or_else(|| (car.gas_pedal(), car.brake_pedal()))
}

impl Dashboard {
    pub(super) fn draw_pedals(&mut self, painter: &Painter, fit: &Fit, brake: f32, gas: f32) {
        let art = self.art;
        let painter = painter.with_clip_rect(fit.rect(art.footwell));
        for (name, pedal, pressure) in
            [("brake", &art.pedals.brake, brake), ("accelerator", &art.pedals.accelerator, gas)]
        {
            // Keep the full arm above the canvas until after travel and scaling.
            let sprite = self
                .sprites
                .sprite(&painter, SpriteKey::Layer(name), Rect::EVERYTHING, || {
                    art.layer(name).iter().collect()
                })
                .expect("embedded pedal has a silhouette");
            let t = pedal.depth(pressure);
            let pivot = Pos2::from(pedal.pivot);
            let scale = vec2(1. - t * pedal.scale_loss[0], 1. - t * pedal.scale_loss[1]);
            let project = |p: Pos2| pivot + (p - pivot) * scale + vec2(0., t * pedal.travel);
            let area = Rect::from_min_max(project(sprite.area.min), project(sprite.area.max));
            let offset = SHADOW_REST + (SHADOW_PRESSED - SHADOW_REST) * t;
            let brightness = Color32::from_gray(((1. - DIMMING * t) * 255.) as u8);
            for (area, tint) in [
                (area.translate(offset), Color32::from_black_alpha(SHADOW_ALPHA)),
                (area, brightness),
            ] {
                let mut mesh = Mesh::with_texture(sprite.texture.id());
                // The arms fade under the column across the first 15% of the footwell.
                let start = art.footwell.top().max(area.top());
                let fade = art.footwell.top() + ARM_FADE * art.footwell.height();
                for (y, color) in
                    [(start, Color32::TRANSPARENT), (fade, tint), (area.bottom(), tint)]
                {
                    let v = (y - area.top()) / area.height();
                    for u in [0., 1.] {
                        let uv = pos2(u, v);
                        mesh.vertices.push(Vertex {
                            pos: fit.pos(area.lerp_inside(uv.to_vec2())),
                            uv,
                            color,
                        });
                    }
                }
                mesh.indices.extend([0, 1, 2, 1, 3, 2, 2, 3, 4, 3, 5, 4]);
                painter.add(mesh);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Bsi, Command, Displays, DrivingCommand};
    use super::*;
    use eframe::egui::{self, Event};
    use std::time::Instant;

    fn press(foot: Foot) -> Pos2 {
        art::rect(foot.pedal(art::artwork()).hit).center()
    }

    #[test]
    fn the_brake_holds_creep_through_the_dead_zone_and_regrabs_without_overtravel() {
        let art = art::artwork();
        let mut pedals = Pedals { exposed: true, ..Default::default() };
        let p = press(Foot::Brake);
        let down = |h| Pointer::Move(p + vec2(0., h * art.footwell.height()));
        let mut send = |event| {
            pedals.handle(art, event, 2000.);
            pedals.pressures()
        };
        assert_eq!(send(Pointer::Press(p)), (20., 0.));
        assert!((send(down(0.1)).0 - 14.).abs() < 0.001);
        assert_eq!(send(down(0.21)), (8., 0.));
        assert_eq!(send(down(0.41)), (8., 0.));
        assert_eq!(send(Pointer::Release(None)), (8., 0.));
        assert_eq!(send(Pointer::Press(p)), (8., 0.));
        assert_eq!(send(down(0.21)), (8., 0.));
        assert_eq!(send(down(0.23)), (0., 0.));
        assert_eq!(send(down(0.0)), (0., 0.));
    }

    #[test]
    fn pressure_is_exclusive_and_the_accelerator_can_reach_zero_directly() {
        let art = art::artwork();
        let mut pedals = Pedals { exposed: true, ..Default::default() };
        let p = press(Foot::Accelerator);
        let mut send = |event| {
            pedals.handle(art, event, 2000.);
            pedals.pressures()
        };
        assert_eq!(send(Pointer::Press(press(Foot::Brake))), (20., 0.));
        assert_eq!(send(Pointer::Press(p)), (0., 10.));
        assert_eq!(send(Pointer::Move(p - vec2(0., 300.))), (0., 100.));
        assert_eq!(send(Pointer::Release(None)), (0., 100.));
        assert_eq!(send(Pointer::Press(p)), (0., 100.));
        assert_eq!(send(Pointer::Move(p + vec2(0., 250.))), (0., 0.));
        assert_eq!(send(Pointer::Press(press(Foot::Brake))), (20., 0.));
    }

    #[test]
    fn cancelling_the_drag_retains_pressure_and_blocks_further_movement() {
        let mut dashboard = Dashboard::new(&egui::Context::default(), false);
        let (tx, _) = crate::events::channel();
        dashboard.pedals.exposed = true;
        dashboard.pedals.handle(dashboard.art, Pointer::Press(press(Foot::Brake)), 1500.);
        dashboard.cancel_capture(&tx);
        assert_eq!(dashboard.pedals.handle(dashboard.art, Pointer::Move(Pos2::ZERO), 1500.), None);
        assert_eq!(dashboard.pedals.pressures(), (20., 0.));
    }

    #[test]
    fn the_limiter_cannot_lift_the_drivers_foot() {
        use crate::events::{InputEvent, Key, KeyAction, LimitCruise, WheelButton};
        let mut car = Bsi::default();
        let mut now = Instant::now();
        car.switch_ignition(true, now);
        car.shift(crate::bsi::GearSelector::Drive, now).unwrap();
        car.apply(&InputEvent::LimitCruise(LimitCruise::Limit), now);
        car.apply(
            &InputEvent::Key {
                key: Key::Wheel(WheelButton::CruiseMemory),
                action: KeyAction::Press,
            },
            now,
        );
        car.apply_driving(DrivingCommand::Pedals { gas: 80., brake: 0. }, now);
        for _ in 0..100 {
            now += crate::bsi::DRIVING_TICK;
            car.tick(now);
        }
        assert!(car.dynamics().gas_pedal() < 80.);
        assert_eq!(positions(&car), (80., 0.));
    }

    #[test]
    fn the_closed_laptop_edge_does_not_press_the_accelerator() {
        let art = art::artwork();
        let mut pedals = Pedals { exposed: true, ..Default::default() };
        pedals.handle(art, Pointer::Press(press(Foot::Brake)), 1500.);
        let edge = pos2(750., 1461.);
        assert_eq!(Foot::hit(art, edge), None);
        assert_eq!(pedals.handle(art, Pointer::Press(edge), 1500.), None);
        assert_eq!(pedals.pressures(), (20., 0.));
    }

    #[test]
    fn a_regrabbed_accelerator_can_release_at_the_bottom_edge() {
        let art = art::artwork();
        let mut pedals = Pedals { exposed: true, ..Default::default() };
        let mut send = |event| pedals.handle(art, event, 1500.);
        send(Pointer::Press(press(Foot::Accelerator)));
        send(Pointer::Move(pos2(750., 900.)));
        send(Pointer::Release(None));
        assert_eq!(
            send(Pointer::Press(pos2(750., 1400.))),
            Some(DrivingCommand::Pedals { gas: 100., brake: 0. })
        );
        assert_eq!(
            send(Pointer::Move(pos2(750., 1500.))),
            Some(DrivingCommand::Pedals { gas: 0., brake: 0. })
        );
    }

    #[test]
    fn the_brake_can_release_even_at_the_window_edge() {
        let art = art::artwork();
        let p = press(Foot::Brake);
        let mut pedals = Pedals { exposed: true, ..Default::default() };
        pedals.handle(art, Pointer::Press(p), p.y + 10.);
        pedals.handle(art, Pointer::Move(p + vec2(0., 10.)), p.y + 10.);
        assert_eq!(pedals.pressures(), (0., 0.));
        assert_eq!(art.pedals.brake.depth(8.), 0.32);
    }

    #[test]
    fn regrabbing_uses_only_pressure_accepted_by_the_car() {
        let mut pedals = Pedals::default();
        let art = art::artwork();
        let mut car = Bsi::default();
        let now = Instant::now();
        let gas = press(Foot::Accelerator);
        pedals.begin_frame(&car, true);
        assert_eq!(
            pedals.handle(art, Pointer::Press(gas), 1500.),
            Some(DrivingCommand::Pedals { gas: 10., brake: 0. })
        );
        pedals.handle(art, Pointer::Move(gas - vec2(0., 300.)), 1500.);
        pedals.release();
        car.switch_ignition(true, now);
        pedals.begin_frame(&car, true);
        assert_eq!(
            pedals.handle(art, Pointer::Press(gas), 1500.),
            Some(DrivingCommand::Pedals { gas: 10., brake: 0. })
        );
        car.apply_driving(DrivingCommand::Pedals { gas: 64., brake: 0. }, now);
        car.reset_driving_motion();
        let mut fresh = Pedals::default();
        fresh.begin_frame(&car, true);
        assert_eq!(
            fresh.handle(art, Pointer::Press(gas), 1500.),
            Some(DrivingCommand::Pedals { gas: 64., brake: 0. })
        );
    }

    #[test]
    fn background_frames_discard_queued_pedal_presses() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1344., 756.));
        let p = Fit::cockpit(screen, 1.).pos(press(Foot::Brake));
        let mut dashboard = Dashboard::new(&ctx, false);
        let (tx, _) = crate::events::channel();
        dashboard.pedals.exposed = true;
        for focused in [false, true] {
            let mut raw = egui::RawInput {
                focused,
                screen_rect: Some(screen),
                events: vec![super::super::tests::primary_button(p, true)],
                ..Default::default()
            };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().occluded = Some(focused);
            crate::ui::test_frame(&ctx, raw, |ui| {
                assert!(
                    dashboard
                        .pointer(
                            ui,
                            &Fit::cockpit(screen, 1.),
                            None,
                            &tx,
                            Default::default(),
                            Instant::now()
                        )
                        .1
                        .is_empty()
                );
            });
        }
    }

    #[test]
    fn only_the_fully_closed_laptop_exposes_the_pedals() {
        for closed in [false, true] {
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1344., 756.));
            let fit = Fit::cockpit(screen, 1.);
            let mut dashboard = Dashboard::new(&ctx, false);
            dashboard.laptop_closed = closed;
            let (tx, _) = crate::events::channel();
            let mut vehicle = Bsi::default();
            vehicle.switch_ignition(true, Instant::now());
            let displays = Displays { touchscreen: None, cluster_map: None };
            let mut frame = |events| {
                let raw =
                    egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
                let mut commands = Vec::new();
                crate::ui::test_frame(&ctx, raw, |ui| {
                    commands = dashboard.show(
                        ui,
                        screen,
                        &displays,
                        &vehicle,
                        None,
                        &tx,
                        None,
                        Instant::now(),
                    );
                });
                commands
            };
            frame(vec![]);
            let p = fit.pos(press(Foot::Brake));
            let commands = frame(vec![
                Event::PointerMoved(p),
                super::super::tests::primary_button(p, true),
                super::super::tests::primary_button(p, false),
            ]);
            if closed {
                assert_eq!(
                    commands,
                    [Command::Drive(DrivingCommand::Pedals { gas: 0., brake: 20. })]
                );
            } else {
                assert!(commands.is_empty());
            }
        }
    }
}
