//! The column paddles stay put. Only the chrome lip pulls toward the driver.

use super::{
    art::{Artwork, Paddle, Paint, Shape, geometry::Affine},
    raster::{self, Raster},
};
use eframe::egui::{Pos2, Ui};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Blade {
    Left,
    Right,
}

impl Blade {
    pub(super) fn layer(self) -> &'static str {
        match self {
            Self::Left => "paddle-left",
            Self::Right => "paddle-right",
        }
    }

    fn pose(self, art: &Artwork) -> &Paddle {
        match self {
            Self::Left => &art.paddles.controls.left,
            Self::Right => &art.paddles.controls.right,
        }
    }

    fn command(self) -> super::DrivingCommand {
        match self {
            Self::Left => super::DrivingCommand::GearDown,
            Self::Right => super::DrivingCommand::GearUp,
        }
    }

    pub(super) fn frame(
        self,
        ui: &Ui,
        art: &Artwork,
        pressed: bool,
        commands: &[super::Command],
    ) -> u8 {
        // A complete click between frames still shows the pull before the return.
        if !pressed && commands.contains(&super::Command::Drive(self.command())) {
            ui.ctx().animate_bool_with_time(ui.scope_id().with(self), true, 0.);
            return FRAMES as u8;
        }
        let pose = self.pose(art);
        let ms = if pressed { pose.pull_ms } else { pose.return_ms };
        let t = ui.ctx().animate_bool_with_time_and_easing(
            ui.scope_id().with(self),
            pressed,
            ms / 1000.,
            |t| 1. - (1. - t).powi(3),
        );
        (t * FRAMES).round() as u8
    }

    pub(super) fn shapes(self, art: &Artwork, frame: u8) -> Vec<Shape> {
        let pose = self.pose(art);
        let mut shapes = art.layer(self.layer()).to_vec();
        let lip = &mut shapes[pose.chrome_start..pose.chrome_end];
        let t = f32::from(frame) / FRAMES;
        if let Some(Paint::Gradient(g)) = &mut lip[0].fill {
            let [x, y] = art.paddles.reflection_shift;
            g.transform = Affine::from_array([1., 0., 0., 1., x * t, y * t]).then(&g.transform);
        }
        if let Some(line) = &mut lip[1].stroke
            && let Paint::Solid(color) = &mut line.paint
        {
            line.width += (pose.highlight_width - line.width) * t;
            color.alpha += (pose.highlight_opacity - color.alpha) * t;
        }
        let [x, y] = pose.center;
        let s = 1. + (pose.scale - 1.) * t;
        let zoom = Affine::from_array([s, 0., 0., s, x * (1. - s), y * (1. - s)]);
        for path in lip {
            *path = path.transformed(&zoom);
        }
        shapes
    }
}

// Cache at most a dozen intermediate poses for the 90 ms return stroke.
const FRAMES: f32 = 12.;

pub(super) struct Paddles {
    blades: [(Blade, Raster); 2],
    pub held: Option<Blade>,
}

impl Paddles {
    pub(super) fn new(art: &Artwork) -> Self {
        let blades = [Blade::Left, Blade::Right].map(|blade| {
            let layer = blade.layer();
            let bounds = art.layer_bounds(layer);
            let mut mask = raster::render(art.layer(layer), bounds, 1.)
                .expect("embedded paddle has a silhouette");
            // Keep the resting hit region even when the lip moves.
            let foreground = art
                .lever
                .hit_exclusions
                .iter()
                .filter(|id| id.as_str() != layer)
                .flat_map(|id| art.layer(id));
            if let Some(cover) = raster::render(foreground, bounds, 1.) {
                let offset = cover.area.min - mask.area.min;
                mask.pixmap.draw_pixmap(
                    offset.x as i32,
                    offset.y as i32,
                    cover.pixmap.as_ref(),
                    &tiny_skia::PixmapPaint {
                        blend_mode: tiny_skia::BlendMode::DestinationOut,
                        ..Default::default()
                    },
                    tiny_skia::Transform::identity(),
                    None,
                );
            }
            (blade, mask)
        });
        Self { blades, held: None }
    }

    pub(super) fn handle(&mut self, pointer: super::Pointer) -> Option<super::DrivingCommand> {
        use super::Pointer;
        match pointer {
            Pointer::Press(p) => {
                self.held = self.hit(p);
                return self.held.map(Blade::command);
            }
            Pointer::Release(_) | Pointer::Cancel => self.held = None,
            _ => {}
        }
        None
    }

    pub(super) fn hit(&self, p: Pos2) -> Option<Blade> {
        self.blades.iter().find_map(|(blade, mask)| mask.covers(p).then_some(*blade))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        Command, Dashboard, DrivingCommand, Fit, art::artwork, tests::primary_button,
    };
    use super::*;
    use eframe::egui::{self, Event, Rect, pos2, vec2};
    use std::time::Instant;

    #[test]
    fn a_pull_moves_only_the_chrome() {
        let art = artwork();
        for blade in [Blade::Left, Blade::Right] {
            let rest = art.layer(blade.layer());
            let pulled = blade.shapes(art, FRAMES as u8);
            assert_eq!(rest, blade.shapes(art, 0));
            for (index, (a, b)) in rest.iter().zip(&pulled).enumerate() {
                assert_eq!(a != b, (3..6).contains(&index));
            }
        }
    }

    #[test]
    fn turning_the_wheel_exposes_a_fixed_paddle() {
        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, false);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1344., 756.));
        let fit = Fit::cockpit(screen, 1.);
        let (input, _) = crate::events::channel();
        let mut turned = super::super::steering::Steering::new(artwork());
        turned.advance(-90., true, 1.);
        let p = (180..300)
            .flat_map(|x| (350..530).map(move |y| pos2(x as f32, y as f32)))
            .find(|&p| {
                dashboard.paddles.hit(p) == Some(Blade::Left)
                    && dashboard.layout.steering.covers(p)
                    && !turned.covers(p)
            })
            .unwrap();
        let mut click = |angle| {
            dashboard.layout.steering.advance(angle, true, 1.);
            let p = fit.pos(p);
            let events = vec![primary_button(p, true), primary_button(p, false)];
            let raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let mut commands = Vec::new();
            let mut frame = 0;
            crate::ui::test_frame(&ctx, raw, |ui| {
                commands =
                    dashboard.pointer(ui, &fit, None, &input, Default::default(), Instant::now()).1;
                frame = Blade::Left.frame(
                    ui,
                    artwork(),
                    dashboard.paddles.held == Some(Blade::Left),
                    &commands,
                );
            });
            (commands, frame)
        };
        assert_eq!(click(0.), (vec![], 0));
        assert_eq!(click(-90.), (vec![Command::Drive(DrivingCommand::GearDown)], FRAMES as u8));
    }

    #[test]
    fn each_exposed_paddle_sends_one_shift_and_releases_outside() {
        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, false);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1344., 756.));
        let fit = Fit::cockpit(screen, 1.);
        let (input, _) = crate::events::channel();
        let points = [Blade::Left, Blade::Right].map(|blade| {
            let bounds = artwork().layer_bounds(blade.layer());
            let exposed = (bounds.left() as i32..bounds.right() as i32)
                .flat_map(|x| {
                    (bounds.top() as i32..bounds.bottom() as i32)
                        .map(move |y| pos2(x as f32, y as f32))
                })
                .find(|&p| {
                    dashboard.paddles.hit(p) == Some(blade)
                        && !dashboard.layout.steering.covers(p)
                        && dashboard.layout.press_target(p).is_none()
                })
                .unwrap();
            fit.pos(exposed)
        });
        let mut frame = |events| {
            let raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let mut commands = Vec::new();
            crate::ui::test_frame(&ctx, raw, |ui| {
                commands =
                    dashboard.pointer(ui, &fit, None, &input, Default::default(), Instant::now()).1;
            });
            (commands, dashboard.paddles.held)
        };
        frame(vec![]);
        for (p, blade, command) in [
            (points[0], Blade::Left, DrivingCommand::GearDown),
            (points[1], Blade::Right, DrivingCommand::GearUp),
        ] {
            assert_eq!(
                frame(vec![primary_button(p, true)]),
                (vec![Command::Drive(command)], Some(blade))
            );
            assert_eq!(frame(vec![Event::PointerMoved(Pos2::ZERO)]), (vec![], Some(blade)));
            assert_eq!(frame(vec![primary_button(pos2(-1., -1.), false)]), (vec![], None));
        }
    }
}
