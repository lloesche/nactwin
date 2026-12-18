//! The cockpit, drawn from its artwork (`assets/cockpit`, see `docs/dashboard.md`): the
//! instrument cluster, the vents, the centre console with its touchscreen and keys, the
//! steering wheel, a laptop on the head unit's serial console and, where the car has a
//! telematics box, its roof panel with the SOS and assistance buttons.
//!
//! - `art`: the artwork, typed: layers of painted paths, and the controls' poses;
//! - `raster`: the layers rendered into images once per window size;
//! - `fit`: the scene in the window, and the pointer back in the scene;
//! - `controls`: which part of the scene is which control, and the pointer as input events.
//!
//! The scene is drawn as a stack of images: runs of static layers, and between them the
//! current pose of each control. On top come the head unit's two outputs, the laptop's
//! terminal and the touch feedback of the capacitive keys.

mod art;
mod cluster;
mod cluster_fonts;
mod controls;
mod fit;
mod raster;

use std::time::{Duration, Instant};

use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, Event, MouseWheelUnit, PointerButton, Pos2, Rect,
    TextureId, Ui, Vec2, pos2,
};
use nac_atb::Button as RoofButton;
use nac_cluster::Cluster;
use nac_vuc::can::Vehicle as CarState;

use self::art::{Artwork, Control, Item, artwork};
use self::cluster::{ClusterSlots, RadioArtwork};
use self::controls::{Binding, Controls, Layout, Pointer, Target};
pub use self::fit::Fit;
use self::raster::Sprites;
use crate::console::{ConsoleView, SerialLink};
use crate::events::{InputEvent, InputSender, Key, KeyAction, PanelKey};

/// The cluster's own display and modelled car-reading layers (a separate ECU) around the head
/// unit's map: lit while the ignition is on. Paths inside `Cluster-layout.json`'s replacement
/// ranges are omitted from these plates and drawn with the bundled fonts instead; `cl-radio`'s
/// vector antenna/`FM` icon is drawn conditionally when the head unit reports a radio source.
/// Unmodelled warning lamps, gauges and example readings stay out.
const CLUSTER_DISPLAY: [&str; 8] = [
    "cl-header-art",
    "cl-temperature",
    "cl-fixed-instruments",
    "cl-graduations",
    "cl-speed",
    "cl-status-strip",
    "cl-trip",
    "cl-odometer",
];
/// The prefix of the cluster's layers.
const CLUSTER: &str = "cl-";

/// Mouse-wheel points per rotary step (wheels reporting in points, e.g. touchpads).
const POINTS_PER_STEP: f32 = 40.0;
/// The serial console's font size: in scene units in the laptop, in points when enlarged.
const CONSOLE_FONT: f32 = 15.0;
const CONSOLE_FONT_ENLARGED: f32 = 12.0;
/// The glow over a capacitive key while touched, and while the pointer is over it.
const TOUCH_GLOW: Color32 = Color32::from_rgba_premultiplied(30, 30, 30, 30);
const HOVER_GLOW: Color32 = Color32::from_rgba_premultiplied(10, 10, 10, 10);
const KEY_GLOW_RADIUS: f32 = 14.0;
/// The light in a roof button during its call, and how far it reaches past the button's cap.
const SOS_LIGHT: Color32 = Color32::from_rgba_premultiplied(120, 16, 12, 110);
const ASSISTANCE_LIGHT: Color32 = Color32::from_rgba_premultiplied(110, 84, 20, 110);
const ROOF_LIGHT_WIDTH: f32 = 5.0;
/// Round the scene where the window is wider or taller than it: the cabin's darkness.
const SURROUNDINGS: Color32 = Color32::from_rgb(8, 10, 13);
/// The tint of a picture that has gone stale (its display connection is down).
const STALE_TINT: Color32 = Color32::from_gray(110);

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

/// How long START/STOP is held, once its press has switched the ignition off, before the
/// power is cut as if the battery were disconnected.
pub const POWER_CUT_HOLD: Duration = Duration::from_secs(3);

/// The vehicle as far as the dashboard simulates it.
///
/// Ignition and car-owned instrument readings (`speed`, `gear`, `outside_temperature`, `trip`,
/// `odometer`) live in `can` ([`nac_vuc::can::Vehicle`]), the same model and parked defaults the
/// emulated VUC uses over CAN.
#[derive(Clone, Debug, PartialEq)]
pub struct Vehicle {
    pub hazard: bool,
    /// Shared vehicle state (`ignition`, `speed`, `gear`, `outside_temperature`, `trip`,
    /// `odometer`) from `nac-vuc`.
    pub can: CarState,
    /// When the power is to be cut: START/STOP is held since its press switched the ignition
    /// off.
    power_cut_at: Option<Instant>,
}

impl Default for Vehicle {
    fn default() -> Self {
        Self {
            hazard: false,
            can: CarState { ignition: false, ..CarState::default() },
            power_cut_at: None,
        }
    }
}

impl Vehicle {
    /// Returns whether the vehicle's ignition is on.
    pub fn ignition(&self) -> bool {
        self.can.ignition
    }

    /// Sets the vehicle's ignition state directly (e.g. on `--start` or `--vnc` attach).
    pub fn set_ignition(&mut self, on: bool) {
        self.can.ignition = on;
    }

    /// Reacts to the controls the vehicle owns, at `now`.
    pub fn apply(&mut self, event: &InputEvent, now: Instant) {
        let InputEvent::Key { key: Key::Panel(key), action } = event else {
            return;
        };
        match (key, action) {
            (PanelKey::StartStop, KeyAction::Press) => {
                self.can.ignition = !self.can.ignition;
                self.power_cut_at = (!self.can.ignition).then(|| now + POWER_CUT_HOLD);
            }
            (PanelKey::StartStop, KeyAction::Release) => self.power_cut_at = None,
            (PanelKey::Hazard, KeyAction::Press) => self.hazard = !self.hazard,
            _ => {}
        }
    }

    /// Whether the power is to be cut at `now`: START/STOP has been held for [`POWER_CUT_HOLD`]
    /// since it switched the ignition off. True once per such hold.
    pub fn take_power_cut(&mut self, now: Instant) -> bool {
        let due = self.power_cut_at.is_some_and(|at| now >= at);
        if due {
            self.power_cut_at = None;
        }
        due
    }

    /// When [`take_power_cut`](Self::take_power_cut) is next due, while START/STOP is held.
    pub fn power_cut_at(&self) -> Option<Instant> {
        self.power_cut_at
    }
}

/// A step of drawing the scene.
#[derive(Debug)]
enum Step {
    /// Static layers, rendered together; `lit` ones only while the ignition is on.
    Plate { index: usize, layers: Vec<&'static str>, lit: bool },
    /// A control in its current pose.
    Control(&'static Control, Binding),
}

/// What the sprites are made of: a plate, one layer of a control's pose, or the radio emblem.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum SpriteKey {
    Plate(usize),
    Pose(&'static str),
    ClusterRadio(RadioArtwork),
}

/// The cockpit and its interaction state.
pub struct Dashboard {
    pub vehicle: Vehicle,
    /// Opt-in: draw CAN turn-by-turn guidance in the cluster's map pane when LVDS2 is absent.
    pub cluster_guidance: bool,
    /// The telematics box's call in progress, which lights its roof button.
    pub roof_call: Option<RoofButton>,
    art: &'static Artwork,
    cluster_slots: ClusterSlots,
    steps: Vec<Step>,
    layout: Layout,
    controls: Controls,
    sprites: Sprites<SpriteKey>,
    console: ConsoleView,
    /// The serial console fills the cockpit's space instead of the laptop's screen.
    pub console_enlarged: bool,
}

impl Dashboard {
    /// The cockpit of a car with a telematics box (`roof_panel`: its panel in the roof, with
    /// the SOS and assistance buttons), or without one. Registers the bundled cluster fonts on
    /// `ctx` without overwriting existing font definitions.
    pub fn new(ctx: &egui::Context, roof_panel: bool) -> Self {
        cluster_fonts::register_fonts(ctx);
        let art = artwork();
        let cluster_slots = ClusterSlots::from_artwork(art);
        let layout = Layout::new(art, roof_panel);
        Dashboard {
            vehicle: Vehicle::default(),
            cluster_guidance: false,
            roof_call: None,
            art,
            cluster_slots,
            steps: steps(art, art.drawing(roof_panel), &layout),
            layout,
            controls: Controls::default(),
            sprites: Sprites::default(),
            console: ConsoleView::default(),
            console_enlarged: false,
        }
    }

    /// Draws the cockpit into `rect` and reports control input to `input`. The `cluster` state
    /// (while the VUC link is up) supplies head-unit readings for the instrument cluster; the
    /// serial `console`, while there is one, is on the laptop.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        displays: &Displays,
        cluster: Option<&Cluster>,
        input: &InputSender,
        console: Option<&SerialLink>,
    ) {
        if self.console_enlarged
            && let Some(link) = console
        {
            self.console.show(ui, rect, link, CONSOLE_FONT_ENLARGED);
            return;
        }
        let fit = Fit::cockpit(rect, ui.ctx().pixels_per_point());
        if !fit.scale().is_normal() {
            // No room (a minimised window): nothing to draw or point at.
            return;
        }
        let hover = self.pointer(ui, &fit, displays.touchscreen.map(|video| video.size), input);

        ui.painter_at(rect).rect_filled(rect, 0.0, SURROUNDINGS);
        let painter = ui.painter_at(fit.bounds());
        self.sprites.begin(ui.ctx(), &fit);
        let art = self.art;
        let layout = cluster_fonts::cluster_layout();
        for step in &self.steps {
            match step {
                Step::Plate { lit, .. } if *lit && !self.vehicle.ignition() => {}
                Step::Plate { index, layers, lit } => {
                    self.sprites.draw(&painter, &fit, SpriteKey::Plate(*index), || {
                        layers
                            .iter()
                            .flat_map(|id| {
                                art.layer(id)
                                    .iter()
                                    .enumerate()
                                    .filter(move |&(path_idx, _)| {
                                        !(*lit && layout.is_replaced_path(id, path_idx))
                                    })
                                    .map(|(_, shape)| shape)
                            })
                            .collect()
                    });
                }
                Step::Control(control, binding) => {
                    let layer = control.layer(self.controls.pose(*binding));
                    let shapes = || art.layer(layer).iter().collect();
                    self.sprites.draw(&painter, &fit, SpriteKey::Pose(layer), shapes);
                }
            }
        }

        self.key_glow(&painter, &fit, hover);
        self.roof_light(&painter, &fit);
        let map = displays.cluster_map.filter(|_| self.vehicle.ignition());
        for (video, screen) in [(map, art.navigation), (displays.touchscreen, art.touchscreen)] {
            if let Some(video) = video {
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                let tint = if video.live { Color32::WHITE } else { STALE_TINT };
                painter.image(video.texture, fit.rect(screen), uv, tint);
            }
        }
        if self.vehicle.ignition() {
            let radio_emblem = cluster::radio_artwork(cluster);
            let radio_paths = radio_emblem.paths(layout);
            if !radio_paths.is_empty() {
                self.sprites.draw(&painter, &fit, SpriteKey::ClusterRadio(radio_emblem), || {
                    art.layer("cl-radio").get(radio_paths).into_iter().flatten().collect()
                });
            }
            let show_guidance = self.cluster_guidance && map.is_none();
            cluster::draw(
                &painter,
                &fit,
                &self.cluster_slots,
                &self.vehicle.can,
                cluster,
                show_guidance,
            );
        }
        if let Some(link) = console {
            let font_size = CONSOLE_FONT * fit.scale();
            self.console.show(ui, fit.rect(art.console), link, font_size);
        }
    }

    /// Takes in this frame's pointer input over the cockpit and shows what the pointer is over;
    /// returns where it is in the scene, unless something lies over the cockpit there.
    fn pointer(
        &mut self,
        ui: &Ui,
        fit: &Fit,
        touch: Option<Vec2>,
        input: &InputSender,
    ) -> Option<Pos2> {
        let ctx = ui.ctx();
        let (events, hover) = ui.input(|i| (i.events.clone(), i.pointer.hover_pos()));
        let area = ui.clip_rect().intersect(fit.bounds());
        // Only where nothing (a popup, the drop hint) lies over the cockpit.
        let ours = |pos: Pos2| area.contains(pos) && ctx.layer_id_at(pos) == Some(ui.layer_id());
        let mut out = Vec::new();
        self.controls.set_touchscreen(touch, &mut out);
        for event in events {
            let pointer = match event {
                Event::PointerButton {
                    pos, button: PointerButton::Primary, pressed: true, ..
                } if ours(pos) => Pointer::Press(fit.scene(pos)),
                Event::PointerButton { button: PointerButton::Primary, pressed: false, .. } => {
                    Pointer::Release
                }
                Event::PointerMoved(pos) => Pointer::Move(fit.scene(pos)),
                Event::MouseWheel { unit, delta, .. } => match hover.filter(|&pos| ours(pos)) {
                    Some(pos) => Pointer::Wheel {
                        at: fit.scene(pos),
                        steps: match unit {
                            MouseWheelUnit::Point => delta.y / POINTS_PER_STEP,
                            MouseWheelUnit::Line | MouseWheelUnit::Page => delta.y,
                        },
                    },
                    None => continue,
                },
                Event::WindowFocused(false) => Pointer::Cancel,
                _ => continue,
            };
            self.controls.handle(&self.layout, pointer, &mut out);
        }
        out.into_iter().for_each(|event| input.send(event));

        let hover = hover.filter(|&pos| ours(pos)).map(|pos| fit.scene(pos));
        let target = hover.and_then(|at| {
            let rotary = self.layout.rotary_at(at).map(Target::Rotary);
            self.layout.press_target(at).or(rotary)
        });
        let cursor = match target {
            _ if self.controls.is_dragging() => Some(CursorIcon::ResizeVertical),
            Some(Target::Key(_)) => Some(CursorIcon::PointingHand),
            Some(Target::Rotary(_)) => Some(CursorIcon::ResizeVertical),
            Some(Target::Touchscreen) if touch.is_some() => Some(CursorIcon::Crosshair),
            _ => None,
        };
        if let Some(cursor) = cursor {
            ctx.set_cursor_icon(cursor);
        }
        hover
    }

    /// The light in the roof button whose call is in progress: a ring round its cap.
    fn roof_light(&self, painter: &egui::Painter, fit: &Fit) {
        let Some(button) = self.roof_call else { return };
        let light = match button {
            RoofButton::Sos => SOS_LIGHT,
            RoofButton::Assistance => ASSISTANCE_LIGHT,
        };
        let lit = Binding::Key(Key::Roof(button));
        // The button among the drawing's controls: there is none in a car without the box.
        let control = self.steps.iter().find_map(|step| match step {
            Step::Control(control, binding) if *binding == lit => Some(*control),
            _ => None,
        });
        let Some(control) = control else { return };
        let cap = fit.rect(self.art.layer_bounds(control.layer(art::Pose::Rest)));
        let stroke = egui::Stroke::new(ROOF_LIGHT_WIDTH * fit.scale(), light);
        painter.circle_stroke(cap.center(), cap.width() / 2.0, stroke);
    }

    /// A capacitive key's glow while it is touched or the pointer (`hover`, in the scene) is
    /// over it.
    fn key_glow(&self, painter: &egui::Painter, fit: &Fit, hover: Option<Pos2>) {
        for key in self.layout.keys.iter().filter(|k| k.is_capacitive()) {
            let glow = if self.controls.is_held(Key::Panel(key.key)) {
                TOUCH_GLOW
            } else if hover.is_some_and(|p| key.area.contains(p)) {
                HOVER_GLOW
            } else {
                continue;
            };
            let radius = CornerRadius::same((KEY_GLOW_RADIUS * fit.scale()).round() as u8);
            painter.rect_filled(fit.rect(key.area), radius, glow);
        }
    }
}

/// How to draw `items` of the artwork: its layers in order, the cluster's readings left out,
/// static runs merged into plates, and the controls between them.
fn steps(
    art: &'static Artwork,
    items: impl Iterator<Item = &'static Item>,
    layout: &Layout,
) -> Vec<Step> {
    let mut steps: Vec<Step> = Vec::new();
    let mut plates = 0;
    for item in items {
        match item {
            Item::Control(index) => {
                steps.push(Step::Control(&art.controls[*index], layout.binding(*index)));
            }
            Item::Layer(id) if is_reading(id) => {}
            Item::Layer(id) => {
                let lit = CLUSTER_DISPLAY.contains(&id.as_str());
                match steps.last_mut() {
                    Some(Step::Plate { layers, lit: last_lit, .. }) if *last_lit == lit => {
                        layers.push(id);
                    }
                    _ => {
                        steps.push(Step::Plate { index: plates, layers: vec![id], lit });
                        plates += 1;
                    }
                }
            }
        }
    }
    steps
}

/// The cluster's example readings, baked into the artwork.
fn is_reading(layer: &str) -> bool {
    layer.starts_with(CLUSTER) && !CLUSTER_DISPLAY.contains(&layer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scene_draws_in_order_without_the_clusters_readings() {
        let art = artwork();
        let steps = steps(art, art.drawing(false), &Layout::new(art, false));
        let plates: Vec<(&Vec<&str>, bool)> = steps
            .iter()
            .filter_map(|s| match s {
                Step::Plate { layers, lit, .. } => Some((layers, *lit)),
                Step::Control(..) => None,
            })
            .collect();
        let lit: Vec<&str> =
            plates.iter().filter(|(_, lit)| *lit).flat_map(|(l, _)| l.iter().copied()).collect();
        assert_eq!(lit, CLUSTER_DISPLAY);
        let drawn: Vec<&str> = plates.iter().flat_map(|(l, _)| l.iter().copied()).collect();
        let dropped: Vec<&str> = art
            .order
            .iter()
            .filter_map(|item| match item {
                Item::Layer(id) if !drawn.contains(&id.as_str()) => Some(id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            dropped,
            [
                "cl-passenger",
                "cl-seatbelt",
                "cl-seating",
                "cl-radio",
                "cl-clock",
                "cl-dipped-beam",
                "cl-gear",
                "cl-cruise",
                "cl-speed-limit",
                "cl-proximity",
                "cl-doors",
                "cl-brake",
                "cl-fuel",
            ]
        );
        // START/STOP between the console's keys and the driver's side, which overlaps it.
        let position = |wanted: &str| {
            steps.iter().position(|s| match s {
                Step::Plate { layers, .. } => layers.contains(&wanted),
                Step::Control(control, _) => control.id == wanted,
            })
        };
        assert!(position("hu-car") < position("hu-start"));
        assert!(position("hu-start") < position("driver"));
        assert!(position("pause") < position("volume-emboss"));
        // The laptop and the screens last, the screens on top.
        let Some(Step::Plate { layers, .. }) = steps.last() else { panic!("{steps:?}") };
        assert!(layers.ends_with(&["laptop", "uart-console", "lvds-navigation", "lvds-touch"]));
    }

    #[test]
    fn the_roof_panel_is_drawn_over_the_scene_only_in_a_car_with_the_box() {
        let ids = |dashboard: &Dashboard| -> Vec<&str> {
            dashboard
                .steps
                .iter()
                .flat_map(|step| match step {
                    Step::Plate { layers, .. } => layers.clone(),
                    Step::Control(control, _) => vec![control.id.as_str()],
                })
                .collect()
        };
        let ctx = egui::Context::default();
        let with = Dashboard::new(&ctx, true);
        assert!(ids(&with).ends_with(&["oh-panel", "oh-sos", "oh-assistance"]));
        let plates: Vec<usize> = with
            .steps
            .iter()
            .filter_map(|s| match s {
                Step::Plate { index, .. } => Some(*index),
                Step::Control(..) => None,
            })
            .collect();
        assert!(plates.iter().enumerate().all(|(i, index)| i == *index), "{plates:?}");
        let without = Dashboard::new(&ctx, false);
        assert!(!ids(&without).iter().any(|id| id.starts_with("oh-")));
    }

    #[test]
    fn dashboard_draws_with_ignition_on_without_explicit_font_registration() {
        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, true);
        dashboard.vehicle.set_ignition(true);
        dashboard.cluster_guidance = true;

        let mut cluster = Cluster::default();
        cluster.apply(nac_cluster::can_id::CLOCK, &[17, 6, 15, 10, 5, 0, 0, 0]);
        cluster.apply(nac_cluster::can_id::INFO_NAV2, &[50, 0xff, 0x08, 0x00]);
        let mut fm = vec![0x00, 0x09, 0x24, 0x0a];
        fm.extend_from_slice(b"hr3");
        cluster.apply(nac_cluster::can_id::AUDIO_EXPORT, &fm);
        let mut zoom = vec![0x6d, 0b1111_0000, 0, 0, 0, 0, 6];
        zoom.extend_from_slice(b"Mainzer Landstr.");
        cluster.apply(nac_cluster::can_id::NAV_MATT_GEN2, &zoom);

        let (input, _) = crate::events::channel();
        let displays = Displays { touchscreen: None, cluster_map: None };
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let mut output =
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                dashboard.show(ui, screen, &displays, Some(&cluster), &input, None);
            });
        output.textures_delta.clear();
        assert!(!output.shapes.is_empty());
    }

    fn panel(key: PanelKey, action: KeyAction) -> InputEvent {
        InputEvent::Key { key: Key::Panel(key), action }
    }

    #[test]
    fn vehicle_keys() {
        let (mut vehicle, now) = (Vehicle::default(), Instant::now());
        assert!(!vehicle.ignition(), "the car starts switched off");
        vehicle.apply(&panel(PanelKey::StartStop, KeyAction::Press), now);
        assert!(vehicle.ignition());
        vehicle.apply(&panel(PanelKey::Hazard, KeyAction::Press), now);
        assert!(vehicle.hazard);
        vehicle.apply(&panel(PanelKey::Media, KeyAction::Press), now);
        vehicle.apply(&panel(PanelKey::Hazard, KeyAction::Release), now);
        assert!(vehicle.hazard);
    }

    #[test]
    fn holding_start_stop_after_switching_off_cuts_the_power_once() {
        let (mut vehicle, now) = (Vehicle::default(), Instant::now());
        let later = |secs| now + Duration::from_secs(secs);
        let start_stop = |action| panel(PanelKey::StartStop, action);

        // Switching on, however long the press, cuts nothing.
        vehicle.apply(&start_stop(KeyAction::Press), now);
        assert!(!vehicle.take_power_cut(later(10)));
        vehicle.apply(&start_stop(KeyAction::Release), later(10));

        // A short press switches off.
        vehicle.apply(&start_stop(KeyAction::Press), later(20));
        assert!(!vehicle.ignition());
        vehicle.apply(&start_stop(KeyAction::Release), later(21));
        assert!(!vehicle.take_power_cut(later(30)));

        // A held one cuts the power once the hold is long enough, and only once.
        vehicle.apply(&start_stop(KeyAction::Press), later(40));
        vehicle.apply(&start_stop(KeyAction::Release), later(41));
        assert!(vehicle.ignition(), "switched on again");
        vehicle.apply(&start_stop(KeyAction::Press), later(50));
        assert!(!vehicle.take_power_cut(later(52)));
        assert_eq!(vehicle.power_cut_at(), Some(later(50) + POWER_CUT_HOLD));
        assert!(vehicle.take_power_cut(later(53)));
        assert!(!vehicle.take_power_cut(later(54)));
    }
}
