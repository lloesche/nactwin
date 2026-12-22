//! The cockpit, drawn from its artwork (`assets/cockpit`, see `docs/dashboard.md`): the
//! instrument cluster, the vents, the centre console with its touchscreen and keys, the
//! steering wheel, a laptop on the head unit's serial console and, where the car has a
//! telematics box, its roof panel with the SOS and assistance buttons.
//!
//! - `art`: the artwork, typed: layers of painted paths, and the controls' poses;
//! - `hatch`: repeatable 45° diagonal tile hatching over static and moving cluster tiles;
//! - `laptop`: the folding serial console and the footwell behind it;
//! - `pedals` and `paddles`: retained foot pressure and momentary column shifts;
//! - `lever`: the column gear selector, its exposed grab area and the detent before manual mode;
//! - `motion`: pure state machine, timing tables and display-list composer for the upper panel;
//! - `upper`: thin executor that draws the upper panel's display list;
//! - `raster`: the layers rendered into images once per window size;
//! - `fit`: the scene in the window, and the pointer back in the scene;
//! - `controls`: which part of the scene is which control, and the pointer as input events.
//!
//! The scene is drawn as a stack of images: runs of static layers, the upper instrument panel's
//! display list at `cl-header-art`'s position, and between them the current pose of each control.
//! On top come the lower touchscreen output, the laptop's terminal and the touch feedback of the
//! capacitive keys.

mod art;
mod cluster;
mod cluster_fonts;
mod controls;
mod fit;
mod hatch;
mod laptop;
mod lever;
mod motion;
mod paddles;
mod pedals;
mod raster;
mod steering;
pub mod theme;
mod upper;

use std::time::Instant;

use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, Event, MouseWheelUnit, PointerButton, Pos2, Rect,
    TextureId, Ui, Vec2, pos2,
};
use nac_atb::Button as RoofButton;
use nac_cluster::{Cluster, PersonalConfig, PersonalWidget};
use nac_vuc::can::ClusterDisplayMode;
use nac_vuc::can::Vehicle as CarState;

use self::art::{Artwork, Control, Item, MotionRecipe, artwork};
use self::cluster::{AccOverlayText, ClusterSlots, RadioArtwork};
use self::controls::{Binding, Controls, Layout, Pointer, Target};
pub use self::fit::Fit;
use self::motion::{ClusterMotion, Scene, Telltales};
use self::paddles::Blade;
use self::raster::Sprites;
use self::theme::{ClusterPalette, ThemeColors};
use crate::bsi::{Bsi, DrivingCommand, GearSelector, RegulationDisplay};
use crate::console::{ConsoleView, SerialLink};
use crate::events::{InputEvent, InputSender, Key, PanelKey};

/// The first cluster layer in `cockpit.json`, where `Step::UpperPanel` is drawn.
const CLUSTER_HEADER: &str = "cl-header-art";
/// The navigation display's black backdrop layer in `cockpit.json`, owned by `Step::UpperPanel`.
const LVDS_NAVIGATION: &str = "lvds-navigation";
/// The prefix of the cluster's layers, all owned by `Step::UpperPanel`.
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

/// A picture from the head unit's cluster LVDS2 output paired with the display mode under which
/// that texture was uploaded (`FullScreen` or `Window`).
#[derive(Clone, PartialEq)]
pub struct ClusterVideo {
    /// Keeping a handle lets a fading slot finish displaying its last Window frame.
    pub texture: egui::TextureHandle,
    /// False while the picture is stale.
    pub live: bool,
    pub mode: ClusterDisplayMode,
}

/// What the cockpit's screens show this frame.
#[derive(Clone, PartialEq)]
pub struct Displays {
    /// The head unit's first output; `None` while the unit is off or hasn't switched the output
    /// on, which leaves the panel dark.
    pub touchscreen: Option<Video>,
    /// The head unit's second output, for the cluster's map area, paired with its upload mode.
    pub cluster_map: Option<ClusterVideo>,
}

/// Default for showing CAN turn-by-turn navigation guidance in the cluster's map pane when no
/// live LVDS2 feed is present.
pub const DEFAULT_CLUSTER_GUIDANCE: bool = true;

/// Which view the 12" upper instrument panel shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpperDisplay {
    /// Ignition off, car asleep (switched off / locked): upper panel dark.
    Dark,
    /// Ignition off, car awake (unlocked or doors open before starting): pre-start prompt.
    PreStart,
    /// Ignition on: full instrument cluster and LVDS2 navigation pane.
    Cluster,
}
/// A step of drawing the scene.
#[derive(Debug)]
enum Step {
    /// The column selector moves between the fixed driver layers.
    Lever,
    /// The footwell's pedals, below the wheel: turned, it reaches over them.
    Pedals,
    Wheel(&'static str),
    Paddle(Blade),
    /// Static layers, rendered together into one sprite.
    Plate {
        index: usize,
        layers: Vec<&'static str>,
    },
    /// The 12" upper instrument panel, composed as one display list per frame.
    UpperPanel,
    /// A control in its current pose.
    Control(&'static Control, Binding),
    /// The overhead console's posed lighting overlays, drawn over its unlit button poses.
    OverheadLights,
}

/// What the sprites are made of: a static plate, one layer of a control's pose, a control's
/// rotating cap symbol at one discrete step, an upper-panel layer, layer slice, composited layer
/// group or recipe, the radio emblem, or the tachometer needle at one discrete step.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum SpriteKey {
    LaptopScreen,
    Lever(GearSelector, u8),
    Paddle(Blade, u8),
    Plate(usize),
    Pose(&'static str),
    ControlCap(&'static str, u16),
    Layer(&'static str),
    PersonalLayer(&'static str),
    LayerSlice(&'static str, usize, usize),
    Group(&'static [&'static str]),
    Recipe {
        backdrop: Option<&'static str>,
        recipe: MotionRecipe,
        translated: bool,
    },
    AccOverlay {
        backdrop: Option<&'static str>,
        recipe: MotionRecipe,
        distance: motion::AccDistance,
        text: AccOverlayText,
    },
    Regulation(RegulationDisplay),
    PersonalAccMarkers(motion::AccDistance),
    AnzeigenBackdrop,
    RevStrip,
    SpeedStrip,
    ClusterRadio(RadioArtwork),
    RpmNeedle(u16),
}

/// The column selector, paddle clicks and pedal pressures requested by the driver.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Command {
    /// The column selector requests a new position.
    Shift(GearSelector),
    /// The driver uses a pedal, paddle or steering wheel.
    Drive(DrivingCommand),
}

/// The cockpit and its interaction state.
pub struct Dashboard {
    /// Draw CAN turn-by-turn guidance in the cluster's map pane when no live LVDS2 picture is shown.
    pub cluster_guidance: bool,
    art: &'static Artwork,
    cluster_slots: ClusterSlots,
    motion: ClusterMotion,
    last_window: Option<ClusterVideo>,
    /// Defining colours currently baked into `palette` (`None` in attach mode or before a local
    /// machine starts, when `palette` is [`ClusterPalette::builtin`]).
    active_theme: Option<ThemeColors>,
    palette: ClusterPalette,
    steps: Vec<Step>,
    layout: Layout,
    controls: Controls,
    pedals: pedals::Pedals,
    paddles: paddles::Paddles,
    gate: lever::Gate,
    lever: lever::Lever,
    sprites: Sprites<SpriteKey>,
    console: ConsoleView,
    /// Whether the serial console laptop is folded down.
    pub laptop_closed: bool,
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
        motion::check(art).expect("the embedded artwork matches the cluster motion spec (tested)");
        let cluster_slots = ClusterSlots::from_artwork(art);
        let layout = Layout::new(art, roof_panel);
        Dashboard {
            cluster_guidance: DEFAULT_CLUSTER_GUIDANCE,
            art,
            cluster_slots,
            motion: ClusterMotion::default(),
            last_window: None,
            active_theme: None,
            palette: ClusterPalette::builtin(&art.brick_colors),
            steps: steps(art, roof_panel, &layout),
            layout,
            controls: Controls::default(),
            pedals: Default::default(),
            paddles: paddles::Paddles::new(art),
            gate: lever::Gate::new(art),
            lever: lever::Lever::default(),
            sprites: Sprites::default(),
            console: ConsoleView::default(),
            laptop_closed: false,
            console_enlarged: false,
        }
    }

    /// Updates the cluster's active theme defining colours at `now`, invalidating only cached
    /// themed cluster sprites when the resolved palette changes and triggering the mosaic brick
    /// wipe on live transitions between two themed palettes. Passing `None` falls back cleanly to
    /// [`ClusterPalette::builtin`] without animating.
    pub fn set_theme_colors(
        &mut self,
        colors: Option<ThemeColors>,
        upper: UpperDisplay,
        now: Instant,
    ) {
        self.motion.observe(upper, now);
        if self.active_theme == colors {
            return;
        }
        if self.active_theme.is_some() && colors.is_some() {
            self.motion.trigger_theme_change(now);
        }
        self.active_theme = colors;
        self.palette = match colors {
            Some(c) => ClusterPalette::derive(c),
            None => ClusterPalette::builtin(&self.art.brick_colors),
        };
        self.sprites.retain(|key| match key {
            SpriteKey::Layer(id) | SpriteKey::LayerSlice(id, _, _) => !theme::is_themed_layer(id),
            SpriteKey::Group(ids) => !ids.iter().any(|&id| theme::is_themed_layer(id)),
            SpriteKey::Recipe { backdrop, recipe, .. }
            | SpriteKey::AccOverlay { backdrop, recipe, .. } => {
                !backdrop.is_some_and(theme::is_themed_layer)
                    && !self.art.recipe(*recipe).iter().any(|id| theme::is_themed_layer(id))
            }
            SpriteKey::AnzeigenBackdrop => false,
            SpriteKey::LaptopScreen
            | SpriteKey::Paddle(..)
            | SpriteKey::Lever(..)
            | SpriteKey::Plate(_)
            | SpriteKey::Pose(_)
            | SpriteKey::ControlCap(_, _)
            | SpriteKey::PersonalLayer(_)
            | SpriteKey::PersonalAccMarkers(_)
            | SpriteKey::Regulation(_)
            | SpriteKey::RevStrip
            | SpriteKey::SpeedStrip
            | SpriteKey::RpmNeedle(_)
            | SpriteKey::ClusterRadio(_) => true,
        });
    }

    /// Feeds cockpit input events to the dashboard's cluster animation state machine at `now`,
    /// observing `vehicle` (upper display phase and BSI `BLACK_PANEL` blackout) first so input
    /// never depends on a prior cockpit paint frame. Returns `true` when the cluster's visual
    /// state changed and a repaint should be scheduled.
    pub fn apply_input(&mut self, event: &InputEvent, vehicle: &Bsi, now: Instant) -> bool {
        self.motion.observe(vehicle.upper_display(), now);
        let blackout_changed = self.motion.set_blackout(vehicle.can().black_panel, now);
        self.motion.apply(event, now, &self.art.motion_timing) || blackout_changed
    }

    /// Desired LVDS2 video mode for the head unit's cluster display (`0x2d7`): `FullScreen` while
    /// lit and showing `Navigation`, `Window` while lit and showing `Personal` with `Navigation`
    /// configured in either slot, and `NoVideo` otherwise.
    pub fn cluster_display_mode(
        &self,
        upper: UpperDisplay,
        cluster: Option<&Cluster>,
    ) -> ClusterDisplayMode {
        if upper != UpperDisplay::Cluster || self.motion.is_blackout() {
            return ClusterDisplayMode::NoVideo;
        }
        match self.motion.view() {
            motion::ClusterView::Navigation => ClusterDisplayMode::FullScreen,
            motion::ClusterView::Personal
                if personal_slots(cluster).contains(&PersonalWidget::Navigation) =>
            {
                ClusterDisplayMode::Window
            }
            _ => ClusterDisplayMode::NoVideo,
        }
    }

    /// Whether the cluster's Dark blackout endpoint is active (for integration tests).
    #[cfg(test)]
    pub(crate) fn is_cluster_blackout(&self) -> bool {
        self.motion.is_blackout()
    }

    /// Presses and holds a centre-console key as the mouse would (for integration tests).
    #[cfg(test)]
    pub(crate) fn press_panel_key(&mut self, key: PanelKey, input: &InputSender) {
        let area = self.layout.keys.iter().find(|k| k.key == key).unwrap().area;
        let mut out = Vec::new();
        self.controls.handle(&self.layout, Pointer::Press(area.center()), &mut out);
        out.into_iter().for_each(|event| input.send(event));
    }

    /// Draws the cockpit into `rect` at `now` and reports control input to `input`. The simulated
    /// `vehicle` BSI (CAN state, door state, and upper display phase) drives the instrument
    /// cluster; the `cluster` state (while the VUC link is up) supplies head-unit readings; the
    /// serial `console`, while there is one, is on the laptop. Returns the driver’s requests.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        displays: &Displays,
        vehicle: &Bsi,
        cluster: Option<&Cluster>,
        input: &InputSender,
        console: Option<&SerialLink>,
        now: Instant,
    ) -> Vec<Command> {
        self.motion.observe(vehicle.upper_display(), now);
        self.motion.set_blackout(vehicle.can().black_panel, now);
        if self.console_enlarged
            && let Some(link) = console
        {
            self.cancel_capture(input);
            self.console.show(ui, rect, link, CONSOLE_FONT_ENLARGED);
            return Vec::new();
        }
        let fit = Fit::cockpit(rect, ui.ctx().pixels_per_point());
        if !fit.scale().is_normal() {
            // No room (a minimised window): release any held control and draw nothing.
            self.cancel_capture(input);
            return Vec::new();
        }
        let fold = self.laptop_fold(ui);
        self.pedals.begin_frame(vehicle, fold.openness == 0.);
        self.layout.project_laptop(self.art, &fold);
        let driving = vehicle.dynamics().inputs();
        let gear = driving.gear_selector;
        let (hover, requests) = self.pointer(
            ui,
            &fit,
            displays.touchscreen.map(|video| video.size),
            input,
            driving,
            now,
        );

        ui.painter_at(rect).rect_filled(rect, 0.0, SURROUNDINGS);
        let painter = ui.painter_at(fit.bounds());
        self.sprites.begin(ui.ctx(), &fit);
        let art = self.art;
        let can = vehicle.can();
        let scene = Scene {
            telltales: Telltales {
                brake: can.handbrake,
                blind_spot: can.aids.blind_spot,
                door_open: vehicle.driver_door_open(),
            },
            feed: displays.cluster_map.as_ref().map(|m| m.mode),
            guidance: self.cluster_guidance && cluster::has_guidance(cluster),
            personal: personal_slots(cluster),
            ..Scene::default()
        };
        let upper_ops = self.motion.frame(now, scene, &art.motion_timing);
        // The VUC switches to NoVideo as soon as the last navigation slot is deselected.
        // Hold one texture only while the display list still paints the outgoing map.
        if !upper_ops.iter().any(|op| matches!(op.paint, motion::Paint::Feed { .. })) {
            self.last_window = None;
        } else if let Some(map) = &displays.cluster_map
            && self.last_window.as_ref() != Some(map)
        {
            self.last_window = (map.mode == ClusterDisplayMode::Window).then(|| map.clone());
        }
        let upper_ctx = upper::UpperContext {
            art,
            slots: &self.cluster_slots,
            vehicle: can,
            cluster,
            palette: &self.palette,
            map: displays.cluster_map.as_ref().or(self.last_window.as_ref()),
            acc_distance: self.motion.acc_distance(),
            regulation: vehicle.regulation().display(),
        };
        for step in &self.steps {
            match step {
                Step::Plate { index, layers } => {
                    self.sprites.draw(&painter, &fit, SpriteKey::Plate(*index), || {
                        layers.iter().flat_map(|id| art.layer(id).iter()).collect()
                    });
                }
                // The open laptop hides them.
                Step::Pedals if fold.openness < 1. => {
                    let (gas, brake) = pedals::positions(vehicle);
                    pedals::draw(&mut self.sprites, art, &painter, &fit, brake, gas);
                }
                Step::Pedals => {}
                Step::Wheel(layer) => {
                    self.sprites.draw_rotated(
                        &painter,
                        &fit,
                        SpriteKey::Layer(layer),
                        steering::PIVOT,
                        self.layout.steering.rotation(),
                        || art.layer(layer).iter().collect(),
                    );
                }
                Step::Paddle(blade) => {
                    let frame = blade.frame(ui, art, self.paddles.held == Some(*blade), &requests);
                    self.sprites.draw(&painter, &fit, SpriteKey::Paddle(*blade, frame), || {
                        blade.shapes(art, frame)
                    });
                }
                Step::Lever => {
                    let travel = self.lever.travel(gear);
                    self.sprites.draw(&painter, &fit, SpriteKey::Lever(gear, travel), || {
                        let pose = self.gate.transform(gear, travel);
                        art.layer("gear-lever")
                            .iter()
                            .map(|shape| shape.transformed(&pose))
                            .collect()
                    });
                }
                Step::UpperPanel => {
                    upper::draw(&painter, &fit, &mut self.sprites, &upper_ctx, &upper_ops);
                }
                Step::Control(control, binding) => {
                    let layer = control.layer(self.controls.pose(*binding));
                    let shapes = || art.layer(layer).iter().collect();
                    if binding.on_wheel() {
                        self.sprites.draw_rotated(
                            &painter,
                            &fit,
                            SpriteKey::Pose(layer),
                            steering::PIVOT,
                            self.layout.steering.rotation(),
                            shapes,
                        );
                    } else {
                        self.sprites.draw(&painter, &fit, SpriteKey::Pose(layer), shapes);
                    }
                    if let Some(cap) = &control.rotating_cap
                        && let Binding::Knob { push, turn } = *binding
                    {
                        let step = cap.step_index(self.controls.rotary_position(turn));
                        let offset = cap.offset(self.controls.is_held(push));
                        self.sprites.draw_offset(
                            &painter,
                            &fit,
                            SpriteKey::ControlCap(control.id.as_str(), step),
                            offset,
                            || vec![cap.symbol_at(step)],
                        );
                    }
                }
                Step::OverheadLights => {
                    draw_overhead_lights(
                        &painter,
                        &fit,
                        &mut self.sprites,
                        art,
                        &self.controls,
                        can,
                    );
                }
            }
        }

        self.key_glow(&painter, &fit, hover);
        if let Some(video) = displays.touchscreen {
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            let tint = if video.live { Color32::WHITE } else { STALE_TINT };
            painter.image(video.texture, fit.rect(art.touchscreen), uv, tint);
        }
        self.show_laptop(ui, &fit, console, fold);
        if let Some(delay) = self.motion.next_change(now) {
            if delay.is_zero() {
                ui.ctx().request_repaint();
            } else {
                ui.ctx().request_repaint_after(delay);
            }
        }
        requests
    }

    /// Advances the wheel after this frame's pointer events, including a released rim.
    pub(crate) fn steer(
        &mut self,
        ctx: &egui::Context,
        car: f32,
        follow: bool,
    ) -> Option<DrivingCommand> {
        let (command, repaint) =
            self.layout.steering.advance(car, follow, ctx.input(|i| i.stable_dt));
        if repaint {
            ctx.request_repaint();
        }
        command
    }

    /// Releases any active cockpit capture and forwards the resulting release/touch-up events.
    pub fn cancel_capture(&mut self, input: &InputSender) {
        let mut out = Vec::new();
        self.pedals.release();
        self.paddles.held = None;
        self.lever = lever::Lever::default();
        self.layout.steering.release();
        self.controls.handle(&self.layout, Pointer::Cancel, &mut out);
        out.into_iter().for_each(|event| input.send(event));
    }

    /// Takes in this frame's pointer input over the cockpit and shows what the pointer is over;
    /// returns the uncovered hover point in scene units and the driver’s requests.
    fn pointer(
        &mut self,
        ui: &Ui,
        fit: &Fit,
        touch: Option<Vec2>,
        input: &InputSender,
        driving: crate::bsi::DrivingInputs,
        now: Instant,
    ) -> (Option<Pos2>, Vec<Command>) {
        // A queued press must not undo release_lost_controls on a background frame.
        if ui.input(|i| i.viewport().visible() == Some(false)) {
            self.cancel_capture(input);
            return (None, Vec::new());
        }
        let gear = driving.gear_selector;
        let mut commands = Vec::new();
        let ctx = ui.ctx();
        let gate = &self.gate;
        let mut shift = None;
        let (events, hover, focused) =
            ui.input(|i| (i.events.clone(), i.pointer.hover_pos(), i.raw.focused));
        let area = ui.clip_rect().intersect(fit.bounds());
        // Only where nothing (a popup, the drop hint) lies over the cockpit.
        let ours = |pos: Pos2| area.contains(pos) && ctx.layer_id_at(pos) == Some(ui.layer_id());
        let mut out = Vec::new();
        self.controls.set_touchscreen(touch, &mut out);
        // Preview.html leaves a margin for full release at the window edge.
        const RELEASE_MARGIN: f32 = 12.;
        let bottom =
            fit.scene(ui.input(|i| i.viewport_rect().max) - egui::vec2(0., RELEASE_MARGIN)).y;
        for event in events {
            let pointer = match event {
                Event::PointerButton {
                    pos, button: PointerButton::Primary, pressed: true, ..
                } if focused && ours(pos) => Pointer::Press(fit.scene(pos)),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: false,
                    ..
                } => Pointer::Release(ours(pos).then(|| fit.scene(pos))),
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
                Event::WindowFocused(false)
                | Event::Touch { phase: egui::TouchPhase::Cancel, .. } => Pointer::Cancel,
                _ => continue,
            };
            self.controls.handle(&self.layout, pointer, &mut out);
            if self.controls.has_capture()
                || matches!(pointer, Pointer::Press(p) if self.layout.covered(p))
            {
                self.layout.steering.release();
            } else {
                self.layout.steering.handle(pointer, driving.steering_deg);
            }
            if self.controls.has_capture()
                || self.layout.steering.held()
                || matches!(pointer, Pointer::Press(p) if self.layout.steering.covers(p))
            {
                self.lever = lever::Lever::default();
                continue;
            }
            if let Some(command) = self
                .paddles
                .handle(pointer)
                .or_else(|| self.pedals.handle(self.art, pointer, bottom))
            {
                commands.push(Command::Drive(command));
                continue;
            }
            // Keep the last stop crossed in this frame in order with pedal and paddle inputs.
            if let Some(target) = self.lever.handle(gate, gear, pointer, now) {
                shift = Some((commands.len(), target));
            }
        }
        if let Some(delay) = self.lever.hold(gate, now) {
            if delay.is_zero() {
                shift = Some((commands.len(), GearSelector::Manual));
            } else {
                ctx.request_repaint_after(delay);
            }
        }
        if let Some(delay) = self.controls.settle(now) {
            ctx.request_repaint_after(delay);
        }
        out.into_iter().for_each(|event| input.send(event));

        let hover = hover.filter(|&pos| ours(pos)).map(|pos| fit.scene(pos));
        let target = hover.and_then(|at| self.layout.press_target(at));
        if target == Some(Target::Key(Key::Panel(PanelKey::StartStop))) {
            egui::Tooltip::always_open(
                ctx.clone(),
                ui.layer_id(),
                ui.scope_id().with("start"),
                egui::PopupAnchor::Pointer,
            )
            .show(|ui| {
                ui.label(if self.pedals.exposed {
                    "To start, press the brake and START."
                } else {
                    "To start, press the brake and START. The laptop covers the pedals: click the \
                     top edge of its screen to close it."
                });
            });
        }
        let cursor = match target {
            _ if self.controls.is_dragging() => Some(CursorIcon::ResizeVertical),
            _ if self.lever.dragging() || self.layout.steering.held() => Some(CursorIcon::Grabbing),
            None if !self.controls.has_capture()
                && hover.is_some_and(|p| {
                    !self.layout.steering.covers(p) && self.paddles.hit(p).is_some()
                }) =>
            {
                Some(CursorIcon::PointingHand)
            }
            None if !self.controls.has_capture()
                && self.pedals.exposed
                && hover.is_some_and(|p| pedals::Foot::hit(self.art, p).is_some()) =>
            {
                Some(CursorIcon::ResizeVertical)
            }
            None if !self.controls.has_capture()
                && hover.is_some_and(|p| {
                    !self.layout.covered(p)
                        && (self.layout.steering.rim(p)
                            || (gate.hit(gear, p) && !self.layout.steering.covers(p)))
                }) =>
            {
                Some(CursorIcon::Grab)
            }
            Some(Target::Key(_)) => Some(CursorIcon::PointingHand),
            Some(Target::Wheel { .. }) => Some(CursorIcon::ResizeVertical),
            Some(Target::Touchscreen) if touch.is_some() => Some(CursorIcon::Crosshair),
            _ => None,
        };
        if let Some(cursor) = cursor {
            ctx.set_cursor_icon(cursor);
        }
        if let Some((index, target)) = shift.filter(|&(_, target)| target != gear) {
            commands.insert(index, Command::Shift(target));
        }
        (hover, commands)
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

/// How to draw the artwork's scene (and roof panel when `roof_panel` is true): static runs
/// merged into plates, the 12" upper panel inserted once at `cl-header-art`'s position (owning
/// all `cl-*`, `pre-*` and `lvds-navigation` layers), the controls between them, and the overhead
/// console's lighting overlays on top when the roof panel is present.
fn steps(art: &'static Artwork, roof_panel: bool, layout: &Layout) -> Vec<Step> {
    let mut steps: Vec<Step> = Vec::new();
    let mut plates = 0;
    for item in art.drawing(roof_panel) {
        match item {
            Item::Control(index) => {
                steps.push(Step::Control(&art.controls[*index], layout.binding(*index)));
            }
            Item::Layer(id) if matches!(id.as_str(), "laptop" | "uart-console") => {}
            Item::Layer(id) if id == &art.wheel_base => {
                steps.extend([Step::Pedals, Step::Wheel(id)]);
            }
            Item::Layer(id) if id == art::VOLUME_EMBOSS => steps.push(Step::Wheel(id)),
            Item::Layer(id) if id == "paddle-left" => steps.push(Step::Paddle(Blade::Left)),
            Item::Layer(id) if id == "paddle-right" => steps.push(Step::Paddle(Blade::Right)),
            Item::Layer(id) if id == "gear-lever" => steps.push(Step::Lever),
            Item::Layer(id) if id == CLUSTER_HEADER => {
                steps.push(Step::UpperPanel);
            }
            Item::Layer(id) if is_upper_panel_layer(id) => {}
            Item::Layer(id) => match steps.last_mut() {
                Some(Step::Plate { layers, .. }) => layers.push(id.as_str()),
                _ => {
                    steps.push(Step::Plate { index: plates, layers: vec![id.as_str()] });
                    plates += 1;
                }
            },
        }
    }
    if roof_panel {
        steps.push(Step::OverheadLights);
    }
    steps
}

/// Draws the overhead console's backlighting (`assistance`, `sos`) and recessed SOS status LED
/// (`indicator`) over the unlit button poses, matching each button's rest/pressed pose.
fn draw_overhead_lights(
    painter: &egui::Painter,
    fit: &Fit,
    sprites: &mut Sprites<SpriteKey>,
    art: &'static Artwork,
    controls: &Controls,
    vehicle: &CarState,
) {
    let lights = &art.overhead_lights;
    let assistance_pressed = controls.is_held(Key::Roof(RoofButton::Assistance));
    let sos_pressed = controls.is_held(Key::Roof(RoofButton::Sos));
    let mut draw = |layer: &'static str| {
        sprites.draw(painter, fit, SpriteKey::Pose(layer), || art.layer(layer).iter().collect());
    };
    if vehicle.is_ignition_on() {
        draw(lights.assistance.layer(assistance_pressed));
        draw(lights.sos.layer(sos_pressed));
    }
    if sos_indicator(vehicle) {
        draw(lights.indicator.layer(sos_pressed));
    }
}

/// Layers owned by the upper-panel composer (`Step::UpperPanel`).
fn is_upper_panel_layer(layer: &str) -> bool {
    layer.starts_with(CLUSTER) || layer == LVDS_NAVIGATION
}

/// Whether the overhead SOS button's recessed red status LED is lit.
///
/// Lit whenever ignition is on for now. Once the exact real-car LED pattern is known, this can
/// follow the telematics box's state (OK / no network / fault / call).
fn sos_indicator(vehicle: &CarState) -> bool {
    vehicle.is_ignition_on()
}

/// Active `[left, right]` widget pair for `ClusterView::Personal`: honours CAN `0x2e9` verbatim
/// once received, defaulting to `(Navigation, Drehzahlmesser)` before the first `0x2e9`.
fn personal_slots(cluster: Option<&Cluster>) -> [PersonalWidget; 2] {
    cluster.and_then(|c| c.personal).map_or(PersonalConfig::DEFAULT_SLOTS, PersonalConfig::slots)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::events::KeyAction;

    #[test]
    fn the_scene_draws_in_order_with_one_upper_panel_step() {
        let art = artwork();
        let steps = steps(art, false, &Layout::new(art, false));
        let upper_count = steps.iter().filter(|s| matches!(s, Step::UpperPanel)).count();
        assert_eq!(upper_count, 1);

        let drawn: Vec<&str> = steps
            .iter()
            .filter_map(|s| match s {
                Step::Plate { layers, .. } => Some(layers),
                Step::Pedals
                | Step::Wheel(_)
                | Step::Paddle(_)
                | Step::Lever
                | Step::UpperPanel
                | Step::Control(..)
                | Step::OverheadLights => None,
            })
            .flat_map(|l| l.iter().copied())
            .collect();
        // No cluster or lvds-navigation layer stays in static plates: Step::UpperPanel owns them.
        assert!(!drawn.iter().any(|id| id.starts_with(CLUSTER) || *id == LVDS_NAVIGATION));

        let position = |wanted: &str| {
            steps.iter().position(|s| match s {
                Step::Plate { layers, .. } => layers.contains(&wanted),
                Step::Control(control, _) => control.id == wanted,
                Step::Pedals => wanted == "<pedals>",
                Step::Wheel(layer) => wanted == *layer,
                Step::Paddle(blade) => wanted == blade.layer(),
                Step::Lever => wanted == "gear-lever",
                Step::UpperPanel => wanted == "<upper>",
                Step::OverheadLights => wanted == "<overhead-lights>",
            })
        };
        assert!(position("instrument-hood") < position("<upper>"));
        assert!(position("<upper>") < position("vent-rake"));
        assert!(position("<upper>") < position("driver"));
        assert!(position("hu-car") < position("hu-start"));
        assert!(position("hu-start") < position("key-fob"));
        assert!(position("key-fob") < position("driver"));
        assert!(position("driver") < position("<pedals>"));
        assert!(position("<pedals>") < position(&art.wheel_base), "a turned wheel covers them");
        assert!(position("pause") < position("volume-emboss"));
        assert!(steps.iter().any(|s| matches!(s, Step::Wheel("volume-emboss"))));
        assert!(drawn.ends_with(&["lvds-touch"]));
    }

    #[test]
    fn dragging_from_the_touchscreen_suppresses_the_lever_cursor_until_release() {
        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, false);
        let (input, _) = crate::events::channel();
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let fit = Fit::cockpit(screen, 1.0);
        let tip = fit.pos(pos2(792.0, 44.0));
        let touch = fit.pos(artwork().touchscreen.center());
        let mut cursor = |events| {
            let raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            crate::ui::test_frame(&ctx, raw, |ui| {
                dashboard.pointer(
                    ui,
                    &fit,
                    Some(egui::vec2(800.0, 480.0)),
                    &input,
                    Default::default(),
                    Instant::now(),
                );
            })
            .platform_output
            .cursor_icon
        };
        cursor(vec![]);
        assert_eq!(cursor(vec![Event::PointerMoved(tip)]), CursorIcon::Grab);
        assert_ne!(
            cursor(vec![
                Event::PointerMoved(touch),
                primary_button(touch, true),
                Event::PointerMoved(tip)
            ]),
            CursorIcon::Grab
        );
        assert_eq!(cursor(vec![primary_button(tip, false)]), CursorIcon::Grab);
    }

    #[test]
    fn hovering_start_explains_the_brake_prompt() {
        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, true);
        let (input, _) = crate::events::channel();
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let fit = Fit::cockpit(screen, 1.0);
        let start = artwork().controls.iter().find(|c| c.id == "hu-start").unwrap();
        let art::Area::Ellipse { center, .. } = &start.area else {
            panic!("expected an elliptical START target");
        };
        let hover = Event::PointerMoved(fit.pos(*center));
        for _ in 0..3 {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                events: vec![hover.clone()],
                ..Default::default()
            };
            let output = crate::ui::test_frame(&ctx, raw, |ui| {
                dashboard.pointer(ui, &fit, None, &input, Default::default(), Instant::now());
            });
            if output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text().contains("brake and START"))) {
                return;
            }
        }
        panic!("no START tooltip");
    }

    #[test]
    fn the_roof_panel_is_drawn_over_the_scene_only_in_a_car_with_the_box() {
        let ids = |dashboard: &Dashboard| -> Vec<&str> {
            dashboard
                .steps
                .iter()
                .flat_map(|step| match step {
                    Step::Plate { layers, .. } => layers.clone(),
                    Step::Pedals => vec!["<pedals>"],
                    Step::Wheel(layer) => vec![*layer],
                    Step::Paddle(blade) => vec![blade.layer()],
                    Step::Lever => vec!["gear-lever"],
                    Step::UpperPanel => vec!["<upper>"],
                    Step::Control(control, _) => vec![control.id.as_str()],
                    Step::OverheadLights => vec!["<overhead-lights>"],
                })
                .collect()
        };
        let ctx = egui::Context::default();
        let with = Dashboard::new(&ctx, true);
        assert!(ids(&with).ends_with(&[
            "oh-panel",
            "oh-sos",
            "oh-assistance",
            "<overhead-lights>"
        ]));
        let plates: Vec<usize> = with
            .steps
            .iter()
            .filter_map(|s| match s {
                Step::Plate { index, .. } => Some(*index),
                Step::Pedals
                | Step::Wheel(_)
                | Step::Paddle(_)
                | Step::Lever
                | Step::UpperPanel
                | Step::Control(..)
                | Step::OverheadLights => None,
            })
            .collect();
        assert!(plates.iter().enumerate().all(|(i, index)| i == *index), "{plates:?}");
        let without = Dashboard::new(&ctx, false);
        assert!(
            !ids(&without).iter().any(|id| id.starts_with("oh-") || *id == "<overhead-lights>")
        );
    }

    fn collect_painted_shapes(
        shapes: &[egui::epaint::ClippedShape],
    ) -> (Vec<String>, Vec<TextureId>) {
        fn walk(shape: &egui::Shape, texts: &mut Vec<String>, textures: &mut Vec<TextureId>) {
            match shape {
                egui::Shape::Text(text) => texts.push(text.galley.text().to_owned()),
                egui::Shape::Mesh(mesh) => textures.push(mesh.texture_id),
                egui::Shape::Vec(list) => list.iter().for_each(|s| walk(s, texts, textures)),
                _ => {}
            }
        }
        let mut texts = Vec::new();
        let mut textures = Vec::new();
        for clipped in shapes {
            walk(&clipped.shape, &mut texts, &mut textures);
        }
        (texts, textures)
    }

    #[test]
    fn changing_language_reuses_only_sprites_without_the_replaced_letters() {
        use motion::compose::{ClusterView, drawer_pass, steady_cluster};
        use motion::startup::{apply_self_test, steady_pre_start};
        use nac_vuc::can::Language;

        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, false);
        let art = dashboard.art;
        let timing = &art.motion_timing;
        let screen = Rect::from_min_size(Pos2::ZERO, art.size);
        let fit = Fit::cockpit(screen, 1.0);
        // Share the same cache across prompt, navigation waiting, self-test and drawer.
        let mut ops = steady_pre_start(true);
        ops.extend(steady_cluster(ClusterView::Navigation, Scene::default(), timing));
        apply_self_test(2100.0, &mut ops);
        drawer_pass(770.0, &[], false, timing, &mut ops);
        let draw = |dashboard: &mut Dashboard, language| {
            let vehicle = CarState { language, ..Default::default() };
            let out = crate::ui::test_frame(
                &ctx,
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    dashboard.sprites.begin(&ctx, &fit);
                    let frame = upper::UpperContext {
                        art,
                        slots: &dashboard.cluster_slots,
                        vehicle: &vehicle,
                        cluster: None,
                        palette: &dashboard.palette,
                        map: None,
                        acc_distance: dashboard.motion.acc_distance(),
                        regulation: None,
                    };
                    upper::draw(ui.painter(), &fit, &mut dashboard.sprites, &frame, &ops);
                },
            );
            collect_painted_shapes(&out.shapes)
        };
        let english = draw(&mut dashboard, Language::English);
        for label in [
            "Press brake pedal + START",
            "START",
            "Unmapped",
            "area",
            "Oil level correct",
            "Service in 14300 km",
            "or 6 weeks",
            "Dials",
            "Minimal",
            "Personal",
            "Navigation",
            "Driving aids",
        ] {
            assert_eq!(english.0.iter().filter(|s| *s == label).count(), 1, "{label}");
        }
        assert!(dashboard.sprites.keys().any(|key| *key == SpriteKey::Layer(art::PERSONAL_FIELD)));
        let is_translated = |id: &str| {
            cluster::labels::labels(Language::English).is_some_and(|l| l.lettering(id).is_some())
        };
        assert!(!dashboard.sprites.keys().any(|key| match key {
            SpriteKey::Recipe { recipe: MotionRecipe::Service, translated: false, .. } => true,
            SpriteKey::Layer(id) => is_translated(id),
            _ => false,
        }));
        assert!(dashboard.sprites.keys().any(|key| matches!(
            key,
            SpriteKey::Recipe { backdrop: None, recipe: MotionRecipe::Service, translated: true }
        )));
        let german = draw(&mut dashboard, Language::German);
        for label in ["Nicht", "kartographierter", "Bereich"] {
            assert_eq!(german.0.iter().filter(|s| *s == label).count(), 1, "{label}");
        }
        // English replaces 10 German vector outlines (`pre-message`, `pre-start-text`,
        // `service` ×3, `item-0..4`) with text and uses 2 notice lines instead of 3 (+10 + 2 - 3 = +9).
        assert_eq!(english.0.len(), german.0.len() + 9);
        assert!(dashboard.sprites.keys().any(|key| matches!(key, SpriteKey::Layer("pre-message"))));
        assert!(
            dashboard.sprites.keys().any(|key| matches!(key, SpriteKey::Layer("pre-start-text")))
        );
        assert_eq!(draw(&mut dashboard, Language::French), english);
        assert_eq!(draw(&mut dashboard, Language::German), german);
    }

    #[test]
    fn navigation_waiting_renders_localized_notice_inside_pane_without_split_road() {
        use nac_vuc::can::Language;

        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, false);
        let art = dashboard.art;
        let displays = Displays { touchscreen: None, cluster_map: None };
        let (input, _rx) = crate::events::channel();
        let now = Instant::now();
        dashboard.motion.observe(UpperDisplay::Cluster, now);

        for size in [Vec2::new(1600.0, 900.0), Vec2::new(960.0, 540.0)] {
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            let fit = Fit::cockpit(screen, 1.0);
            let pane_win = fit.rect(art.navigation);
            for (language, expected) in [
                (Language::German, &["Nicht", "kartographierter", "Bereich"][..]),
                (Language::English, &["Unmapped", "area"][..]),
                (Language::French, &["Unmapped", "area"][..]),
            ] {
                let mut vehicle = Bsi::default();
                vehicle.set_ignition(true);
                vehicle.set_language(language);
                let out = crate::ui::test_frame(
                    &ctx,
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        dashboard.show(ui, screen, &displays, &vehicle, None, &input, None, now);
                    },
                );
                let mut notice_bounds: Vec<(String, Rect)> = Vec::new();
                for clipped in &out.shapes {
                    if let egui::Shape::Text(text) = &clipped.shape {
                        let s = text.galley.text();
                        if expected.contains(&s) {
                            notice_bounds.push((
                                s.to_owned(),
                                text.galley.mesh_bounds.translate(text.pos.to_vec2()),
                            ));
                        }
                    }
                }
                let painted: Vec<&str> = notice_bounds.iter().map(|(s, _)| s.as_str()).collect();
                assert_eq!(painted, expected, "{language:?} at {size:?}");
                for (line, bounds) in &notice_bounds {
                    assert!(
                        bounds.min.x >= pane_win.center().x && bounds.max.x <= pane_win.max.x,
                        "{line:?} horizontally outside bottom-right pane: {bounds:?} vs {pane_win:?}"
                    );
                    assert!(
                        bounds.min.y >= pane_win.center().y && bounds.max.y <= pane_win.max.y,
                        "{line:?} vertically outside bottom-right pane: {bounds:?} vs {pane_win:?}"
                    );
                }
                for pair in notice_bounds.windows(2) {
                    assert!(
                        pair[0].1.max.y < pair[1].1.min.y,
                        "notice lines {:?} and {:?} overlapped vertically: {:?} vs {:?}",
                        pair[0].0,
                        pair[1].0,
                        pair[0].1,
                        pair[1].1,
                    );
                }
            }
        }
        assert!(dashboard.sprites.keys().any(|key| *key == SpriteKey::Layer(art::PERSONAL_FIELD)));
        assert!(!dashboard.sprites.keys().any(|key| match key {
            SpriteKey::Layer("split-road" | "split-texture") => true,
            SpriteKey::Group(ids) => ids.contains(&"split-road") || ids.contains(&"split-texture"),
            _ => false,
        }));
    }

    #[test]
    fn dashboard_draws_pre_start_reveal_cluster_drawer_dark_and_asleep_views() {
        use crate::bsi::Bsi;
        use crate::events::{Rotary, WheelButton};

        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, true);
        let mut vehicle = Bsi::default();
        let (input, _) = crate::events::channel();
        let touch_tex = TextureId::User(1);
        let map = ctx.load_texture(
            "map",
            egui::ColorImage::filled([4, 4], Color32::WHITE),
            egui::TextureOptions::LINEAR,
        );
        let map_tex = map.id();
        let displays = Displays {
            touchscreen: Some(Video {
                texture: touch_tex,
                size: Vec2::new(800.0, 480.0),
                live: true,
            }),
            cluster_map: Some(ClusterVideo {
                texture: map,
                live: true,
                mode: ClusterDisplayMode::FullScreen,
            }),
        };
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let t0 = Instant::now();
        let draw_frame = |dashboard: &mut Dashboard, vehicle: &Bsi, now: Instant| {
            let out = crate::ui::test_frame(
                &ctx,
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    dashboard.show(ui, screen, &displays, vehicle, None, &input, None, now);
                },
            );
            let mut map_uv = None;
            for clipped in &out.shapes {
                if let egui::Shape::Mesh(mesh) = &clipped.shape
                    && mesh.texture_id == map_tex
                {
                    map_uv =
                        mesh.vertices.iter().map(|v| ((v.uv.x, v.uv.y), (v.uv.x, v.uv.y))).reduce(
                            |((min_x, min_y), (max_x, max_y)), ((x, y), _)| {
                                ((min_x.min(x), min_y.min(y)), (max_x.max(x), max_y.max(y)))
                            },
                        );
                }
            }
            let (texts, textures) = collect_painted_shapes(&out.shapes);
            (texts, textures, map_uv)
        };

        // 0. Default parked & locked cockpit: Dark upper panel, no cluster map.
        assert_eq!(vehicle.upper_display(), UpperDisplay::Dark);
        assert_eq!(
            dashboard.cluster_display_mode(vehicle.upper_display(), None),
            ClusterDisplayMode::NoVideo
        );
        // Observe the initial Dark baseline before unlocking so Dark -> PreStart triggers splash.
        let _ = draw_frame(&mut dashboard, &vehicle, t0);

        // 1. Unlocked (bus awake, ignition off, handbrake on): Dark -> PreStart starts the 3 s
        //    Citroën splash with live trip/odometer and parking-brake lamp, then wipes to prompt.
        let t_unlock = t0 + Duration::from_millis(10);
        vehicle.set_locked(false, t_unlock);
        assert_eq!(vehicle.upper_display(), UpperDisplay::PreStart);
        assert_eq!(
            dashboard.cluster_display_mode(vehicle.upper_display(), None),
            ClusterDisplayMode::NoVideo
        );
        let (splash_texts, splash_tex_brake, _) = draw_frame(&mut dashboard, &vehicle, t_unlock);
        assert_eq!(splash_texts, ["0.0", "10000"]);
        assert!(dashboard.sprites.keys().any(|k| matches!(
            k,
            SpriteKey::Group(ids) if *ids == motion::startup::WELCOME_LAYERS
        )));
        assert!(splash_tex_brake.contains(&touch_tex));
        assert!(!splash_tex_brake.contains(&map_tex));

        // Releasing the parking brake drops the parking-brake sprite while keeping the splash.
        vehicle.set_handbrake(false);
        let (splash_texts_no_brake, splash_tex_no_brake, _) =
            draw_frame(&mut dashboard, &vehicle, t_unlock + Duration::from_millis(10));
        assert_eq!(splash_texts_no_brake, ["0.0", "10000"]);
        assert_eq!(splash_tex_brake.len(), splash_tex_no_brake.len() + 1);

        // After 4200 ms the header brick wipe completes on the steady brake+START prompt.
        let t_prompt = t_unlock + Duration::from_millis(4200);
        let (pre_texts, pre_tex_no_brake, _) = draw_frame(&mut dashboard, &vehicle, t_prompt);
        assert_eq!(pre_texts, ["0.0", "10000"]);
        assert!(pre_tex_no_brake.contains(&touch_tex));
        assert!(!pre_tex_no_brake.contains(&map_tex));

        // 2. Ignition on: starts the 2050 ms reveal + 7200 ms self-test (map absent at t = 0,
        //    steady at t = 2050 ms with self-test still active, self-test clear by t = 7200 ms).
        vehicle.set_ignition(true);
        assert_eq!(vehicle.upper_display(), UpperDisplay::Cluster);
        assert_eq!(
            dashboard.cluster_display_mode(vehicle.upper_display(), None),
            ClusterDisplayMode::FullScreen
        );
        let t_ign = t_prompt + Duration::from_millis(20);
        let (rev_texts, rev_tex, _) = draw_frame(&mut dashboard, &vehicle, t_ign);
        assert_eq!(rev_texts, ["0.0", "10000"]);
        assert!(rev_tex.contains(&touch_tex));
        assert!(!rev_tex.contains(&map_tex));
        assert!(dashboard.sprites.keys().any(|k| matches!(
            k,
            SpriteKey::Group(ids) if *ids == motion::startup::TELL_TALES_GROUP
        )));
        assert!(dashboard.sprites.keys().any(|k| matches!(
            k,
            SpriteKey::Recipe { backdrop: None, recipe: MotionRecipe::SelfTest, translated: false }
        )));
        assert!(dashboard.sprites.keys().any(|k| matches!(
            k,
            SpriteKey::Group(ids) if *ids == motion::startup::SHORT_BULBS_GROUP
        )));
        assert!(dashboard.sprites.keys().any(|k| matches!(
            k,
            SpriteKey::Layer(id) if *id == motion::startup::COOLANT_BULB_LAYER
        )));

        let t_steady = t_ign + Duration::from_millis(2050);
        let (cluster_texts, cluster_tex, cluster_uv) =
            draw_frame(&mut dashboard, &vehicle, t_steady);
        // Sample-matching values (`P`, `0`) use crisp `recipes.type` outlines, the speed scale uses
        // the moving `SpeedStrip` over fixed `speed-pointer`, and differing readings (`20` °C vs
        // `10`, `0.0` km vs `731.0`, `10000` vs `76738`) render via pure-white font text.
        assert_eq!(cluster_texts, ["20", "0.0", "10000"]);
        for outline in ["speed-gear", "speed-value", "speed-pointer"] {
            assert!(
                dashboard.sprites.keys().any(|k| *k == SpriteKey::Layer(outline)),
                "missing sample outline sprite {outline}"
            );
        }
        assert!(dashboard.sprites.keys().any(|k| *k == SpriteKey::SpeedStrip));
        assert!(cluster_tex.contains(&touch_tex));
        assert!(cluster_tex.contains(&map_tex));
        assert_eq!(cluster_uv, Some(((0.0, 0.0), (768.0 / 800.0, 400.0 / 480.0))));
        assert!(dashboard.sprites.keys().any(|k| matches!(
            k,
            SpriteKey::Recipe { backdrop: None, recipe: MotionRecipe::Service, translated: false }
        )));
        assert!(!dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Layer("speed-unit"))));
        assert!(!dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Layer("cl-speed-limit"))));

        let t_clear = t_ign + Duration::from_millis(7200);
        let (_, clear_tex, _) = draw_frame(&mut dashboard, &vehicle, t_clear);
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Layer("speed-unit"))));
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Layer("cl-speed-limit"))));
        assert!(clear_tex.len() < cluster_tex.len());

        // 3. MODE drawer + switch to Minimal hides speed-scale outlines/fuel and removes map.
        assert!(dashboard.apply_input(
            &InputEvent::Rotate { rotary: Rotary::Mode, steps: 1 },
            &vehicle,
            t_clear + Duration::from_millis(10),
        ));
        assert!(dashboard.apply_input(
            &InputEvent::Rotate { rotary: Rotary::Mode, steps: 2 },
            &vehicle,
            t_clear + Duration::from_millis(20),
        ));
        assert!(dashboard.apply_input(
            &InputEvent::Key { key: Key::Wheel(WheelButton::ModeOk), action: KeyAction::Press },
            &vehicle,
            t_clear + Duration::from_millis(30),
        ));
        let t_minimal = t_clear + Duration::from_millis(30 + 1050);
        let (minimal_texts, minimal_tex, _) = draw_frame(&mut dashboard, &vehicle, t_minimal);
        assert_eq!(
            dashboard.cluster_display_mode(vehicle.upper_display(), None),
            ClusterDisplayMode::NoVideo
        );
        assert_eq!(minimal_texts, ["20", "0.0", "10000"]);
        assert!(minimal_tex.contains(&touch_tex));
        assert!(!minimal_tex.contains(&map_tex));
        assert!(minimal_tex.len() < clear_tex.len());

        // 4. MODE drawer + switch to Fahrhilfen restores scale/fuel while keeping map off.
        assert!(dashboard.apply_input(
            &InputEvent::Rotate { rotary: Rotary::Mode, steps: 1 },
            &vehicle,
            t_minimal + Duration::from_millis(10),
        ));
        assert!(dashboard.apply_input(
            &InputEvent::Rotate { rotary: Rotary::Mode, steps: -3 },
            &vehicle,
            t_minimal + Duration::from_millis(20),
        ));
        assert!(dashboard.apply_input(
            &InputEvent::Key { key: Key::Wheel(WheelButton::ModeOk), action: KeyAction::Press },
            &vehicle,
            t_minimal + Duration::from_millis(30),
        ));
        let t_assist = t_minimal + Duration::from_millis(30 + 1050);
        let (assist_texts, assist_tex, _) = draw_frame(&mut dashboard, &vehicle, t_assist);
        assert_eq!(
            dashboard.cluster_display_mode(vehicle.upper_display(), None),
            ClusterDisplayMode::NoVideo
        );
        assert_eq!(assist_texts, ["20", "0.0", "10000"]);
        assert!(assist_tex.contains(&touch_tex));
        assert!(!assist_tex.contains(&map_tex));
        assert!(assist_tex.len() > minimal_tex.len());

        // 5. Blackout key toggles BSI BLACK_PANEL and plays the 1050 ms mosaic transition into
        //    Dark endpoint, then settles at Minimal (omitting scale & fuel sprites).
        let t_blackout = t_assist + Duration::from_millis(10);
        let display_press =
            InputEvent::Key { key: Key::Wheel(WheelButton::Display), action: KeyAction::Press };
        vehicle.apply(&display_press, t_blackout);
        assert!(dashboard.apply_input(&display_press, &vehicle, t_blackout));
        let (_, blackout_mid_tex, _) =
            draw_frame(&mut dashboard, &vehicle, t_blackout + Duration::from_millis(400));
        assert!(
            blackout_mid_tex.len() > minimal_tex.len(),
            "blackout must animate through mosaic tiles before settling"
        );
        let t_blackout_done = t_blackout + motion::timing::CHANGE_DURATION;
        let (blackout_texts, blackout_tex, _) =
            draw_frame(&mut dashboard, &vehicle, t_blackout_done);
        assert_eq!(
            dashboard.cluster_display_mode(vehicle.upper_display(), None),
            ClusterDisplayMode::NoVideo
        );
        assert_eq!(blackout_texts, ["20", "0.0", "10000"]);
        assert!(blackout_tex.contains(&touch_tex));
        assert!(!blackout_tex.contains(&map_tex));
        assert_eq!(blackout_tex.len(), minimal_tex.len());

        // 6. Ignition off while the car is asleep: asleep upper panel draws no text or cluster_map.
        vehicle.set_ignition(false);
        assert_eq!(vehicle.upper_display(), UpperDisplay::Dark);
        assert_eq!(
            dashboard.cluster_display_mode(vehicle.upper_display(), None),
            ClusterDisplayMode::NoVideo
        );
        let (dark_texts, dark_tex, _) =
            draw_frame(&mut dashboard, &vehicle, t_blackout_done + Duration::from_millis(20));
        assert!(
            dark_texts.is_empty(),
            "asleep view must not paint upper-display text: {dark_texts:?}"
        );
        assert!(dark_tex.contains(&touch_tex));
        assert!(!dark_tex.contains(&map_tex));
        assert!(dark_tex.len() < pre_tex_no_brake.len());
        assert!(dark_tex.len() < cluster_tex.len());
    }

    #[test]
    fn dashboard_draws_with_ignition_on_without_explicit_font_registration() {
        use crate::bsi::Bsi;

        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, true);
        let mut vehicle = Bsi::default();
        vehicle.set_ignition(true);
        dashboard.cluster_guidance = true;

        let mut cluster = Cluster::default();
        cluster.apply(nac_cluster::can_id::BSI_CLOCK, &[17, 6, 15, 10, 5, 0, 0, 0]);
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
        let output = crate::ui::test_frame(
            &ctx,
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                dashboard.show(
                    ui,
                    screen,
                    &displays,
                    &vehicle,
                    Some(&cluster),
                    &input,
                    None,
                    Instant::now(),
                );
            },
        );
        assert!(!output.shapes.is_empty());
    }

    fn panel(
        key: crate::events::PanelKey,
        action: crate::events::KeyAction,
    ) -> crate::events::InputEvent {
        crate::events::InputEvent::Key { key: Key::Panel(key), action }
    }

    #[test]
    fn vehicle_keys() {
        use crate::bsi::Bsi;
        use crate::events::{KeyAction, KeyFobButton, PanelKey};
        let (mut vehicle, now) = (Bsi::default(), std::time::Instant::now());
        assert!(!vehicle.can().is_ignition_on(), "the car starts switched off");
        assert!(vehicle.locked(), "the car starts parked and locked");
        assert_eq!(vehicle.upper_display(), UpperDisplay::Dark);
        vehicle.apply(
            &InputEvent::Key { key: Key::KeyFob(KeyFobButton::Unlock), action: KeyAction::Press },
            now,
        );
        assert!(!vehicle.locked());
        assert_eq!(vehicle.upper_display(), UpperDisplay::PreStart);
        vehicle.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 20.0 });
        vehicle.apply(&panel(PanelKey::StartStop, KeyAction::Press), now);
        assert!(vehicle.can().is_ignition_on());
        assert_eq!(vehicle.upper_display(), UpperDisplay::Cluster);
        vehicle.apply(&panel(PanelKey::Hazard, KeyAction::Press), now);
        assert!(vehicle.hazard());
        vehicle.apply(&panel(PanelKey::Media, KeyAction::Press), now);
        vehicle.apply(&panel(PanelKey::Hazard, KeyAction::Release), now);
        assert!(vehicle.hazard());
        // Switching ignition off keeps PreStart while the BSI bus is awake, then Dark once
        // the bus sleeps (`on_power_off`).
        vehicle.apply(&panel(PanelKey::StartStop, KeyAction::Press), now);
        assert!(!vehicle.can().is_ignition_on());
        assert_eq!(vehicle.upper_display(), UpperDisplay::PreStart);
        vehicle.on_power_off(now);
        assert_eq!(vehicle.upper_display(), UpperDisplay::Dark);
    }

    #[test]
    fn dashboard_theme_recolouring_falls_back_without_table_and_invalidates_only_cluster_sprites() {
        use crate::bsi::Bsi;
        use theme::ThemeColors;

        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, true);
        let mut vehicle = Bsi::default();
        vehicle.set_ignition(true);
        let mut cluster = Cluster::default();
        let mut fm = vec![0x00, 0x09, 0x24, 0x0a];
        fm.extend_from_slice(b"hr3");
        cluster.apply(nac_cluster::can_id::AUDIO_EXPORT, &fm);

        let (input, _) = crate::events::channel();
        let displays = Displays { touchscreen: None, cluster_map: None };
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let t0 = Instant::now();

        let draw = |dashboard: &mut Dashboard, now: Instant| {
            crate::ui::test_frame(
                &ctx,
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    dashboard.show(
                        ui,
                        screen,
                        &displays,
                        &vehicle,
                        Some(&cluster),
                        &input,
                        None,
                        now,
                    );
                },
            );
        };

        // 1. No firmware themes (`None`): uses the built-in artwork palette and renders plates,
        //    poses, radio emblem, invariant cluster layers and themed cluster layers.
        dashboard.set_theme_colors(None, UpperDisplay::Cluster, t0);
        assert!(dashboard.active_theme.is_none());
        draw(&mut dashboard, t0);
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Plate(_))));
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Pose(_))));
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::ClusterRadio(_))));
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Layer("cl-header-art"))));
        assert!(dashboard.sprites.keys().any(|k| *k == SpriteKey::SpeedStrip));
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Layer("speed-pointer"))));
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Layer("fuel-fill"))));

        // 2. First themed palette sets baseline without triggering a wipe and evicts only
        //    themed cluster layers while preserving plates, poses, radio emblem, and invariant
        //    cluster layers such as speed ticks and fuel bar.
        let theme_emerald =
            ThemeColors { header_fill: [24, 152, 92], accent: [24, 152, 92], background: [12; 3] };
        let theme_violet = ThemeColors {
            header_fill: [120, 40, 200],
            accent: [155, 65, 235],
            background: [28, 164, 82],
        };
        let t1 = t0 + Duration::from_millis(20);
        dashboard.set_theme_colors(Some(theme_emerald), UpperDisplay::Cluster, t1);
        assert_eq!(dashboard.motion.next_change(t1), None);
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Plate(_))));
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Pose(_))));
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::ClusterRadio(_))));
        assert!(dashboard.sprites.keys().any(|k| *k == SpriteKey::SpeedStrip));
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Layer("speed-pointer"))));
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Layer("fuel-fill"))));
        assert!(
            !dashboard
                .sprites
                .keys()
                .any(|k| matches!(k, SpriteKey::Layer(id) if theme::is_themed_layer(id)))
        );
        let first_palette = dashboard.palette.clone();
        draw(&mut dashboard, t1);
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Layer("cl-header-art"))));

        // 3. Switching to a second theme derives a new palette, starts the mosaic wipe, and
        //    evicts only themed cluster sprites again while keeping invariant layers cached.
        let t2 = t1 + Duration::from_millis(50);
        dashboard.set_theme_colors(Some(theme_violet), UpperDisplay::Cluster, t2);
        assert_eq!(dashboard.motion.next_change(t2), Some(Duration::ZERO));
        assert_ne!(dashboard.palette, first_palette);
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Plate(_))));
        assert!(dashboard.sprites.keys().any(|k| *k == SpriteKey::SpeedStrip));
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Layer("speed-pointer"))));
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Layer("fuel-fill"))));
        assert!(
            !dashboard
                .sprites
                .keys()
                .any(|k| matches!(k, SpriteKey::Layer(id) if theme::is_themed_layer(id)))
        );

        // 4. Clearing themes (attach mode / firmware reload) reverts cleanly to the built-in
        //    artwork palette.
        dashboard.set_theme_colors(None, UpperDisplay::Cluster, t2 + Duration::from_millis(50));
        assert!(dashboard.active_theme.is_none());
        assert_eq!(dashboard.palette, ClusterPalette::builtin(&dashboard.art.brick_colors));
    }

    #[test]
    fn fahrhilfen_and_minimal_wire_divider_halo_hatches_and_english_acc_labels() {
        use motion::compose::{ClusterView, Op, Paint, steady_cluster};
        use nac_vuc::can::Language;
        use theme::ThemeColors;

        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, false);
        let art = dashboard.art;
        let timing = &art.motion_timing;
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let fit = Fit::cockpit(screen, 1.0);
        let t0 = Instant::now();

        let draw_ops = |dashboard: &mut Dashboard, language: Language, ops: &[Op]| {
            let vehicle =
                CarState { ignition: nac_vuc::can::Ignition::On, language, ..Default::default() };
            let out = crate::ui::test_frame(
                &ctx,
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    dashboard.sprites.begin(&ctx, &fit);
                    let frame = upper::UpperContext {
                        art,
                        slots: &dashboard.cluster_slots,
                        vehicle: &vehicle,
                        cluster: None,
                        palette: &dashboard.palette,
                        map: None,
                        acc_distance: dashboard.motion.acc_distance(),
                        regulation: None,
                    };
                    upper::draw(ui.painter(), &fit, &mut dashboard.sprites, &frame, ops);
                },
            );
            collect_painted_shapes(&out.shapes)
        };

        // 1. Steady Fahrhilfen caches left-tiles, left-hatch, pane-divider, and composited
        //    LayeredRecipe (assist-texture + tile-hatch + Assist).
        let assist_ops = steady_cluster(ClusterView::Fahrhilfen, Scene::default(), timing);
        let _ = draw_ops(&mut dashboard, Language::German, &assist_ops);
        assert!(dashboard.sprites.keys().any(|k| *k == SpriteKey::Layer("left-tiles")));
        assert!(dashboard.sprites.keys().any(|k| *k == SpriteKey::Layer("left-hatch")));
        assert!(dashboard.sprites.keys().any(|k| *k == SpriteKey::Layer("pane-divider")));
        let assist_layered = SpriteKey::Recipe {
            backdrop: Some("assist-texture"),
            recipe: MotionRecipe::Assist,
            translated: false,
        };
        assert!(dashboard.sprites.keys().any(|k| *k == assist_layered));
        // Separate Recipe(Assist) (used during reveal) stays theme-invariant across switches.
        let assist_bare =
            SpriteKey::Recipe { backdrop: None, recipe: MotionRecipe::Assist, translated: false };
        let _ = draw_ops(
            &mut dashboard,
            Language::German,
            &[Op {
                paint: Paint::Recipe(MotionRecipe::Assist),
                opacity: 1.0,
                clip: Some(timing.pane),
            }],
        );
        assert!(dashboard.sprites.keys().any(|k| *k == assist_bare));

        // 2. Steady Minimal caches dark-left, minimal-halo, dark-texture, tile-hatch.
        let minimal_ops = steady_cluster(ClusterView::Minimal, Scene::default(), timing);
        let _ = draw_ops(&mut dashboard, Language::German, &minimal_ops);
        assert!(dashboard.sprites.keys().any(|k| *k == SpriteKey::Layer("dark-left")));
        assert!(dashboard.sprites.keys().any(|k| *k == SpriteKey::Layer("minimal-halo")));
        assert!(dashboard.sprites.keys().any(|k| *k == SpriteKey::Layer("dark-texture")));
        assert!(dashboard.sprites.keys().any(|k| *k == SpriteKey::Layer("tile-hatch")));

        // 3. Theme switch evicts tiled/halo/hatch/base and layered-backdrop sprites while keeping
        //    pane-divider & bare Assist cached.
        dashboard.set_theme_colors(
            Some(ThemeColors {
                header_fill: [0, 0, 0],
                accent: [187, 4, 25],
                background: [7, 7, 7],
            }),
            UpperDisplay::Cluster,
            t0,
        );
        for evicted in [
            SpriteKey::LayerSlice("cl-fixed-instruments", 0, 1),
            SpriteKey::Layer("left-tiles"),
            SpriteKey::Layer("left-hatch"),
            SpriteKey::Layer("dark-texture"),
            SpriteKey::Layer("tile-hatch"),
            SpriteKey::Layer("minimal-halo"),
            assist_layered,
        ] {
            assert!(
                !dashboard.sprites.keys().any(|k| *k == evicted),
                "{evicted:?} must be evicted on theme switch"
            );
        }
        assert!(dashboard.sprites.keys().any(|k| *k == SpriteKey::Layer("pane-divider")));
        assert!(dashboard.sprites.keys().any(|k| *k == assist_bare));

        // 4. Both bare and LayeredRecipe AssistAcc replace assist-title & assist-gap via Labels
        //    in non-German languages and preserve vector outlines in German.
        for paint in [
            Paint::Recipe(MotionRecipe::AssistAcc),
            Paint::LayeredRecipe { backdrop: "assist-texture", recipe: MotionRecipe::AssistAcc },
        ] {
            let acc_ops = [Op { paint, opacity: 1.0, clip: Some(timing.pane) }];
            let (en_texts, _) = draw_ops(&mut dashboard, Language::English, &acc_ops);
            assert_eq!(
                en_texts.iter().filter(|t| *t == "Distance control").count(),
                1,
                "{paint:?}"
            );
            assert_eq!(en_texts.iter().filter(|t| *t == "Normal").count(), 1, "{paint:?}");
            let (de_texts, _) = draw_ops(&mut dashboard, Language::German, &acc_ops);
            assert!(de_texts.is_empty(), "German {paint:?} must use vector outlines: {de_texts:?}");
        }
        assert!(dashboard.sprites.keys().any(|k| matches!(
            k,
            SpriteKey::Recipe { backdrop: None, recipe: MotionRecipe::AssistAcc, translated: true }
        )));
        assert!(dashboard.sprites.keys().any(|k| matches!(
            k,
            SpriteKey::Recipe {
                backdrop: Some("assist-texture"),
                recipe: MotionRecipe::AssistAcc,
                translated: true,
            }
        )));
    }

    #[test]
    fn anzeigen_view_draws_full_gauges_trip_card_and_rev_tape_cleanly() {
        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, false);
        let mut vehicle = Bsi::default();
        vehicle.set_ignition(true);
        let displays = Displays { touchscreen: None, cluster_map: None };
        let (input, _rx) = crate::events::channel();
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let t0 = Instant::now();

        dashboard.motion.observe(UpperDisplay::Cluster, t0);
        // Open MODE drawer on Navigation (3), roll up 3 notches to Anzeigen (0), and confirm.
        assert!(dashboard.apply_input(
            &InputEvent::Rotate { rotary: crate::events::Rotary::Mode, steps: 1 },
            &vehicle,
            t0,
        ));
        assert!(dashboard.apply_input(
            &InputEvent::Rotate { rotary: crate::events::Rotary::Mode, steps: 3 },
            &vehicle,
            t0 + Duration::from_millis(50),
        ));
        assert!(dashboard.apply_input(
            &InputEvent::Key {
                key: Key::Wheel(crate::events::WheelButton::ModeOk),
                action: crate::events::KeyAction::Press,
            },
            &vehicle,
            t0 + Duration::from_millis(100),
        ));
        assert_eq!(dashboard.motion.view(), motion::ClusterView::Anzeigen);
        assert_eq!(
            dashboard.cluster_display_mode(UpperDisplay::Cluster, None),
            ClusterDisplayMode::NoVideo
        );

        // Paint steady Anzeigen after the 1050 ms mosaic finishes: verify full gauges stay present
        // and German mode preserves the artwork outlines while English mode translates via Labels.
        let t_steady = t0 + Duration::from_millis(1200);
        let out_de = crate::ui::test_frame(
            &ctx,
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                dashboard.show(ui, screen, &displays, &vehicle, None, &input, None, t_steady);
            },
        );
        assert!(dashboard.sprites.keys().any(|k| *k == SpriteKey::AnzeigenBackdrop));
        assert!(dashboard.sprites.keys().any(|k| *k == SpriteKey::RevStrip));
        assert!(dashboard.sprites.keys().any(|k| *k == SpriteKey::SpeedStrip));
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Layer("fuel-fill"))));
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Layer("speed-pointer"))));
        for layer in [
            "anzeigen-discs",
            "anzeigen-icons",
            "anzeigen-title",
            "anzeigen-range",
            "anzeigen-usage",
            "anzeigen-timer",
            "anzeigen-channel",
            "anzeigen-pointer",
            "anzeigen-unit",
        ] {
            assert!(
                dashboard.sprites.keys().any(|k| *k == SpriteKey::Layer(layer)),
                "German Anzeigen must preserve outline sprite {layer}"
            );
        }
        let (de_texts, _) = collect_painted_shapes(&out_de.shapes);
        assert!(!de_texts.iter().any(|t| t == "Sofortinformationen"));

        vehicle.set_language(nac_vuc::can::Language::English);
        let out_en = crate::ui::test_frame(
            &ctx,
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                dashboard.show(ui, screen, &displays, &vehicle, None, &input, None, t_steady);
            },
        );
        let (en_texts, _) = collect_painted_shapes(&out_en.shapes);
        assert!(en_texts.iter().any(|t| t == "Current information"), "{en_texts:?}");
        assert!(en_texts.iter().any(|t| t == "rpmx100"), "{en_texts:?}");

        // Switching themes evicts `AnzeigenBackdrop` while keeping `RevStrip` cached.
        let theme_red = theme::ThemeColors {
            header_fill: [0, 0, 0],
            accent: [220, 32, 32],
            background: [12, 12, 12],
        };
        dashboard.set_theme_colors(
            Some(theme_red),
            UpperDisplay::Cluster,
            t_steady + Duration::from_millis(20),
        );
        assert!(!dashboard.sprites.keys().any(|k| *k == SpriteKey::AnzeigenBackdrop));
        assert!(dashboard.sprites.keys().any(|k| *k == SpriteKey::RevStrip));
    }

    #[test]
    fn personal_view_honours_0x2e9_verbatim_and_requests_window_mode_only_with_navigation() {
        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, false);
        let mut vehicle = Bsi::default();
        vehicle.set_ignition(true);
        let map_handle = ctx.load_texture(
            "map",
            egui::ColorImage::filled([4, 4], Color32::WHITE),
            egui::TextureOptions::LINEAR,
        );
        let displays = Displays {
            touchscreen: None,
            cluster_map: Some(ClusterVideo {
                texture: map_handle.clone(),
                live: true,
                mode: ClusterDisplayMode::Window,
            }),
        };
        let (input, _rx) = crate::events::channel();
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let t0 = Instant::now();
        let draw_frame =
            |dashboard: &mut Dashboard, vehicle: &Bsi, cluster: Option<&Cluster>, now: Instant| {
                let no_video = Displays { touchscreen: None, cluster_map: None };
                let current = if dashboard.cluster_display_mode(UpperDisplay::Cluster, cluster)
                    == ClusterDisplayMode::Window
                {
                    &displays
                } else {
                    &no_video
                };
                let out = crate::ui::test_frame(
                    &ctx,
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        dashboard.show(ui, screen, current, vehicle, cluster, &input, None, now);
                    },
                );
                let mut uv_bounds = None;
                for clipped in &out.shapes {
                    if let egui::Shape::Mesh(mesh) = &clipped.shape
                        && mesh.texture_id == map_handle.id()
                    {
                        uv_bounds = mesh
                            .vertices
                            .iter()
                            .map(|v| ((v.uv.x, v.uv.y), (v.uv.x, v.uv.y)))
                            .reduce(|((min_x, min_y), (max_x, max_y)), ((x, y), _)| {
                                ((min_x.min(x), min_y.min(y)), (max_x.max(x), max_y.max(y)))
                            });
                    }
                }
                let (texts, textures) = collect_painted_shapes(&out.shapes);
                (texts, textures, uv_bounds)
            };

        dashboard.motion.observe(UpperDisplay::Cluster, t0);
        // Open MODE drawer on Navigation (3), roll up 1 notch to Personal (2), and confirm.
        assert!(dashboard.apply_input(
            &InputEvent::Rotate { rotary: crate::events::Rotary::Mode, steps: 1 },
            &vehicle,
            t0,
        ));
        assert!(dashboard.apply_input(
            &InputEvent::Rotate { rotary: crate::events::Rotary::Mode, steps: 1 },
            &vehicle,
            t0 + Duration::from_millis(50),
        ));
        assert!(dashboard.apply_input(
            &InputEvent::Key {
                key: Key::Wheel(crate::events::WheelButton::ModeOk),
                action: crate::events::KeyAction::Press,
            },
            &vehicle,
            t0 + Duration::from_millis(100),
        ));
        assert_eq!(dashboard.motion.view(), motion::ClusterView::Personal);

        // Before the first 0x2e9: defaults to (Navigation, Drehzahlmesser) -> Window mode.
        assert_eq!(
            dashboard.cluster_display_mode(UpperDisplay::Cluster, None),
            ClusterDisplayMode::Window
        );
        let t_steady = t0 + Duration::from_millis(1200);
        let (_, textures, uv_bounds) = draw_frame(&mut dashboard, &vehicle, None, t_steady);
        assert!(textures.contains(&map_handle.id()), "default Personal must paint Window map");
        assert_eq!(uv_bounds, Some(((0.0, 0.0), (384.0 / 800.0, 400.0 / 480.0))));
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::RpmNeedle(35))));
        assert!(
            dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::PersonalLayer("rpm-dial")))
        );

        let mut fallback = Bsi::default();
        fallback.set_ignition(true);
        fallback.set_language(nac_vuc::can::Language::French);
        let (texts, _, _) = draw_frame(&mut dashboard, &fallback, None, t_steady);
        assert!(texts.iter().any(|t| t == "rpm"));
        // `"x1000"` matches the sample in `personal-widgets.json` and keeps its vector outline.
        assert!(dashboard.sprites.keys().any(|k| *k == SpriteKey::PersonalLayer("rpm-factor")));

        // First 0x2e9 sets (Blank [2], TripComputer [10]) -> NoVideo, draws Sofortinformationen.
        let mut cluster = Cluster::default();
        assert!(
            cluster.apply(nac_cluster::can_id::CLUSTER_PERSONAL, &[1, 0x04, 0x50, 0, 0, 0, 0, 0])
        );
        assert_eq!(
            dashboard.cluster_display_mode(UpperDisplay::Cluster, Some(&cluster)),
            ClusterDisplayMode::NoVideo
        );
        let start = t_steady + Duration::from_millis(250);
        draw_frame(&mut dashboard, &vehicle, Some(&cluster), start);
        let (_, fading, crop) = draw_frame(
            &mut dashboard,
            &vehicle,
            Some(&cluster),
            start + Duration::from_millis(125),
        );
        assert!(fading.contains(&map_handle.id()));
        assert_eq!(crop, Some(((0.0, 0.0), (384.0 / 800.0, 400.0 / 480.0))));
        let (_, textures2, max_uv2) = draw_frame(
            &mut dashboard,
            &vehicle,
            Some(&cluster),
            start + Duration::from_millis(250),
        );
        assert!(dashboard.last_window.is_none());
        assert!(!textures2.contains(&map_handle.id()), "non-Nav Personal must not paint LVDS2 map");
        assert_eq!(max_uv2, None);
        assert!(
            dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::PersonalLayer("trip-heading")))
        );

        let mut now = start + Duration::from_millis(250);
        let mut settled_frame = |dashboard: &mut Dashboard, vehicle: &Bsi, cluster: &Cluster| {
            draw_frame(dashboard, vehicle, Some(cluster), now);
            now += Duration::from_millis(250);
            draw_frame(dashboard, vehicle, Some(cluster), now)
        };

        // 0x2e9 sets (EngineTemp [5], Navigation [8]) -> Window mode and both temperature gauges.
        assert!(
            cluster.apply(
                nac_cluster::can_id::CLUSTER_PERSONAL,
                &[1, (5 << 1), (8 << 3), 0, 0, 0, 0, 0]
            )
        );
        assert_eq!(
            dashboard.cluster_display_mode(UpperDisplay::Cluster, Some(&cluster)),
            ClusterDisplayMode::Window
        );
        let (_, textures3, uv_bounds3) = settled_frame(&mut dashboard, &vehicle, &cluster);
        assert!(textures3.contains(&map_handle.id()));
        assert_eq!(uv_bounds3, Some(((0.0, 0.0), (384.0 / 800.0, 400.0 / 480.0))));
        assert!(
            dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::PersonalLayer("temp-symbols")))
        );
        assert!(
            !dashboard.sprites.keys().any(|k| matches!(
                k,
                SpriteKey::PersonalLayer("temp-oil-fill" | "temp-coolant-fill")
            ))
        );

        // 0x2e9 sets (DrivingAids [1], Blank [2]) -> NoVideo, draws the Personal car.
        assert!(
            cluster.apply(
                nac_cluster::can_id::CLUSTER_PERSONAL,
                &[1, (1 << 1), (2 << 3), 0, 0, 0, 0, 0]
            )
        );
        assert_eq!(
            dashboard.cluster_display_mode(UpperDisplay::Cluster, Some(&cluster)),
            ClusterDisplayMode::NoVideo
        );
        let (_, textures4, _) = settled_frame(&mut dashboard, &vehicle, &cluster);
        assert!(!textures4.contains(&map_handle.id()));
        assert!(
            dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::PersonalLayer("assist-car")))
        );

        let mut english = Bsi::default();
        english.set_ignition(true);
        english.set_language(nac_vuc::can::Language::English);
        let (texts, _, _) = settled_frame(&mut dashboard, &english, &cluster);
        assert!(texts.iter().any(|t| t == "Distance control"));
        // `"Normal"` matches the sample in `personal-widgets.json` and keeps its vector outline.
        assert!(dashboard.sprites.keys().any(|k| *k == SpriteKey::PersonalLayer("assist-setting")));

        // The next pair uses the same translated labels after its dissolve.
        assert!(
            cluster
                .apply(nac_cluster::can_id::CLUSTER_PERSONAL, &[1, 5 << 1, 10 << 3, 0, 0, 0, 0, 0])
        );
        let (texts, _, _) = settled_frame(&mut dashboard, &english, &cluster);
        assert!(texts.iter().any(|t| t == "Current information"));
        assert!(texts.iter().any(|t| t == "Engine temp."));
    }

    #[test]
    fn overhead_lights_follow_ignition_and_button_poses() {
        const ALL_OVERHEAD: [&str; 10] = [
            "oh-sos-rest",
            "oh-sos-pressed",
            "oh-assistance-rest",
            "oh-assistance-pressed",
            "oh-assistance-lit-rest",
            "oh-assistance-lit-pressed",
            "oh-sos-lit-rest",
            "oh-sos-lit-pressed",
            "oh-indicator-rest",
            "oh-indicator-pressed",
        ];

        let ctx = egui::Context::default();
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let fit = Fit::cockpit(screen, 1.0);
        let displays = Displays { touchscreen: None, cluster_map: None };
        let (input, _) = crate::events::channel();
        let now = Instant::now();
        let mut off = Bsi::default();
        off.set_locked(false, now);
        let mut on = Bsi::default();
        on.set_ignition(true);

        assert!(!sos_indicator(off.can()));
        assert!(sos_indicator(on.can()));

        let assist_pos = fit.pos(pos2(1772.0, 35.0));
        let sos_pos = fit.pos(pos2(1878.0, 35.0));
        let press = |pos| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        };
        let release = |pos| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        };
        let draw_overhead = |dashboard: &mut Dashboard, vehicle: &Bsi, events| {
            let raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let out = crate::ui::test_frame(&ctx, raw, |ui| {
                dashboard.show(ui, screen, &displays, vehicle, None, &input, None, now);
            });
            let (_, textures) = collect_painted_shapes(&out.shapes);
            textures
                .into_iter()
                .filter_map(|tex| {
                    ALL_OVERHEAD
                        .into_iter()
                        .find(|&id| dashboard.sprites.texture_id(&SpriteKey::Pose(id)) == Some(tex))
                })
                .collect::<Vec<_>>()
        };

        // 1. Ignition off (at rest and pressed): unlit button poses only, zero light overlays.
        let mut dash = Dashboard::new(&ctx, true);
        assert_eq!(draw_overhead(&mut dash, &off, vec![]), ["oh-sos-rest", "oh-assistance-rest"]);
        assert_eq!(
            draw_overhead(&mut dash, &off, vec![press(assist_pos)]),
            ["oh-sos-rest", "oh-assistance-pressed"]
        );
        assert_eq!(
            draw_overhead(&mut dash, &off, vec![release(assist_pos), press(sos_pos)]),
            ["oh-sos-pressed", "oh-assistance-rest"]
        );
        assert_eq!(
            draw_overhead(&mut dash, &off, vec![release(sos_pos)]),
            ["oh-sos-rest", "oh-assistance-rest"]
        );

        // 2. Ignition on at rest: unlit caps strictly before rest backlights and SOS indicator.
        assert_eq!(
            draw_overhead(&mut dash, &on, vec![]),
            [
                "oh-sos-rest",
                "oh-assistance-rest",
                "oh-assistance-lit-rest",
                "oh-sos-lit-rest",
                "oh-indicator-rest",
            ]
        );

        // 3. Pressing Assistance switches only Assistance cap & backlight to pressed pose.
        assert_eq!(
            draw_overhead(&mut dash, &on, vec![press(assist_pos)]),
            [
                "oh-sos-rest",
                "oh-assistance-pressed",
                "oh-assistance-lit-pressed",
                "oh-sos-lit-rest",
                "oh-indicator-rest",
            ]
        );

        // 4. Releasing Assistance and pressing SOS returns Assistance to rest and presses SOS
        //    cap, backlight, and recessed indicator together.
        assert_eq!(
            draw_overhead(&mut dash, &on, vec![release(assist_pos), press(sos_pos)]),
            [
                "oh-sos-pressed",
                "oh-assistance-rest",
                "oh-assistance-lit-rest",
                "oh-sos-lit-pressed",
                "oh-indicator-pressed",
            ]
        );

        // 5. Releasing SOS and switching ignition back off extinguishes all three light overlays.
        assert_eq!(
            draw_overhead(&mut dash, &off, vec![release(sos_pos)]),
            ["oh-sos-rest", "oh-assistance-rest"]
        );

        // 6. Without the telematics box (`roof_panel = false`): no overhead sprites even lit.
        let mut without = Dashboard::new(&ctx, false);
        assert!(draw_overhead(&mut without, &on, vec![]).is_empty());
        assert!(
            !without
                .sprites
                .keys()
                .any(|k| matches!(k, SpriteKey::Pose(id) if id.starts_with("oh-")))
        );
    }

    #[test]
    fn dashboard_emits_modelled_telltales_from_vehicle_bsi_and_speed_limit_state() {
        use nac_vuc::can::{DrivingAids, VehicleSettings};

        let ctx = egui::Context::default();
        let displays = Displays { touchscreen: None, cluster_map: None };
        let (input, _rx) = crate::events::channel();
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let now = Instant::now();

        let render = |dashboard: &mut Dashboard, vehicle: &Bsi, cluster: Option<&Cluster>| {
            let out = crate::ui::test_frame(
                &ctx,
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    dashboard.show(ui, screen, &displays, vehicle, cluster, &input, None, now);
                },
            );
            collect_painted_shapes(&out.shapes)
        };

        // Default parked ignition-on BSI with driver's door open: brake, blind-spot, doors and
        // idle speed-limit sign are all active; unmodelled telltales stay absent.
        let mut vehicle = Bsi::default();
        vehicle.set_ignition(true);
        vehicle.set_driver_door(true, now);
        let mut dashboard = Dashboard::new(&ctx, false);
        let _ = render(&mut dashboard, &vehicle, None);
        for layer in ["cl-brake", "cl-proximity", "cl-doors", "cl-speed-limit"] {
            assert!(
                dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Layer(id) if *id == layer)),
                "expected modelled telltale {layer}"
            );
        }
        for unmodelled in
            ["cl-dipped-beam", "cl-cruise", "cl-seatbelt", "cl-seating", "cl-passenger"]
        {
            assert!(
                !dashboard
                    .sprites
                    .keys()
                    .any(|k| matches!(k, SpriteKey::Layer(id) if *id == unmodelled)),
                "unmodelled telltale {unmodelled} must stay off"
            );
        }

        // An authorized numeric speed limit from CAN 0x1e9 replaces the idle `cl-speed-limit`
        // dashes without double-drawing.
        let mut cluster = Cluster::default();
        assert!(cluster.apply(nac_cluster::can_id::INFO_NAV2, &[80, 0xff, 0x08, 0x00]));
        let mut with_limit = Dashboard::new(&ctx, false);
        let (texts_limit, _) = render(&mut with_limit, &vehicle, Some(&cluster));
        assert!(texts_limit.iter().any(|t| t == "80"));
        assert!(
            !with_limit.sprites.keys().any(|k| matches!(k, SpriteKey::Layer("cl-speed-limit"))),
            "idle cl-speed-limit must stay off while numeric 0x1e9 limit is active"
        );

        // Clearing every modelled signal on BSI hides all four telltales.
        vehicle.set_driver_door(false, now);
        vehicle.set_handbrake(false);
        vehicle.restore_switches(
            DrivingAids { blind_spot: false, ..DrivingAids::default() },
            VehicleSettings { speed_advisor: false, ..VehicleSettings::default() },
        );
        let mut all_off = Dashboard::new(&ctx, false);
        let _ = render(&mut all_off, &vehicle, None);
        for layer in ["cl-brake", "cl-proximity", "cl-doors", "cl-speed-limit"] {
            assert!(
                !all_off.sprites.keys().any(|k| matches!(k, SpriteKey::Layer(id) if *id == layer)),
                "{layer} must stay off when its modelled signal is false"
            );
        }
    }

    #[test]
    fn startup_welcome_and_start_medallion_render_cleanly_through_test_frame() {
        use motion::startup::{WELCOME_LAYERS, pre_start_splash_frame, steady_pre_start};
        use nac_vuc::can::Language;

        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, false);
        let art = dashboard.art;
        let timing = &art.motion_timing;
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 900.0));
        let fit = Fit::cockpit(screen, 1.0);

        let draw = |dashboard: &mut Dashboard, language: Language, ops: &[motion::Op]| {
            let vehicle = CarState { language, handbrake: true, ..Default::default() };
            let out = crate::ui::test_frame(
                &ctx,
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    dashboard.sprites.begin(&ctx, &fit);
                    let frame = upper::UpperContext {
                        art,
                        slots: &dashboard.cluster_slots,
                        vehicle: &vehicle,
                        cluster: None,
                        palette: &dashboard.palette,
                        map: None,
                        acc_distance: dashboard.motion.acc_distance(),
                        regulation: None,
                    };
                    upper::draw(ui.painter(), &fit, &mut dashboard.sprites, &frame, ops);
                },
            );
            assert!(
                out.textures_delta.is_empty(),
                "test_frame must drain textures_delta after rasterising startup sprites"
            );
            collect_painted_shapes(&out.shapes)
        };

        // 1. Citroën welcome splash (`pre-start.json` `welcomeOrder`): cached as one Group sprite.
        let welcome_ops = pre_start_splash_frame(0.0, true, timing);
        let (welcome_texts, welcome_textures) =
            draw(&mut dashboard, Language::German, &welcome_ops);
        assert_eq!(welcome_texts, ["0.0", "10000"]);
        assert!(!welcome_textures.is_empty());
        assert!(dashboard.sprites.keys().any(|k| matches!(
            k,
            SpriteKey::Group(ids) if *ids == WELCOME_LAYERS
        )));

        // 2. Pre-start prompt & START medallion in German: preserves artwork vector outlines.
        let pre_ops = steady_pre_start(true);
        let (de_texts, _) = draw(&mut dashboard, Language::German, &pre_ops);
        assert_eq!(de_texts, ["0.0", "10000"]);
        for layer in ["pre-pedals", "pre-message", "pre-start-badge", "pre-start-text"] {
            assert!(
                dashboard.sprites.keys().any(|k| *k == SpriteKey::Layer(layer)),
                "German pre-start must cache vector artwork layer {layer}"
            );
        }

        // 3. Pre-start prompt & START medallion in English: draws translated prompt and START via
        //    bundled Questrial `Labels` with zero missing glyphs alongside the frosted medallions.
        let (en_texts, _) = draw(&mut dashboard, Language::English, &pre_ops);
        assert!(en_texts.iter().any(|t| t == "Press brake pedal + START"));
        assert!(en_texts.iter().any(|t| t == "START"));
    }

    /// Runs one headless cockpit frame through `crate::ui::test_frame`, optionally placing a
    /// foreground overlay over `overlay`, and returns the emitted input and drained egui output.
    fn cockpit_frame(
        ctx: &egui::Context,
        dashboard: &mut Dashboard,
        screen: Rect,
        events: Vec<Event>,
        overlay: Option<Rect>,
    ) -> (Vec<InputEvent>, egui::FullOutput) {
        let (tx, rx) = crate::events::channel();
        let vehicle = Bsi::default();
        let displays = Displays { touchscreen: None, cluster_map: None };
        let raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
        let out = crate::ui::test_frame(ctx, raw, |ui| {
            dashboard.show(ui, screen, &displays, &vehicle, None, &tx, None, Instant::now());
            if let Some(cover) = overlay {
                egui::Area::new(ui.scope_id().with("overlay"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(cover.min)
                    .show(ctx, |ui| {
                        ui.allocate_exact_size(cover.size(), egui::Sense::hover());
                    });
            }
        });
        assert!(
            out.textures_delta.is_empty(),
            "test_frame must drain textures_delta after rasterising cockpit sprites"
        );
        (rx.drain().collect(), out)
    }

    #[test]
    fn clicking_the_bezel_reveals_the_pedals_and_the_edge_reopens_the_laptop() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(1344., 756.));
        let fit = Fit::cockpit(screen, 1.);
        let mut dashboard = Dashboard::new(&ctx, false);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let link = SerialLink::spawn(listener.local_addr().unwrap(), None, || {});
        let (tx, rx) = crate::events::channel();
        let vehicle = Bsi::default();
        let displays = Displays { touchscreen: None, cluster_map: None };
        let mut frame = |click: Option<Pos2>| {
            let events = click
                .map(|pos| {
                    let p = fit.pos(pos);
                    vec![Event::PointerMoved(p), primary_button(p, true), primary_button(p, false)]
                })
                .unwrap_or_default();
            let raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let out = crate::ui::test_frame(&ctx, raw, |ui| {
                dashboard.show(
                    ui,
                    screen,
                    &displays,
                    &vehicle,
                    None,
                    &tx,
                    Some(&link),
                    Instant::now(),
                );
            });
            assert!(rx.drain().next().is_none());
            let painted = |key| {
                dashboard.sprites.texture_id(&key).and_then(|id| painted_mesh_rect(&out.shapes, id))
            };
            let index = |key| {
                let id = dashboard.sprites.texture_id(&key)?;
                out.shapes.iter().position(|shape| matches!(&shape.shape, egui::Shape::Mesh(mesh) if mesh.texture_id == id))
            };
            if let Some(frame) = index(SpriteKey::LaptopScreen) {
                let art = dashboard.art;
                let deck =
                    SpriteKey::LayerSlice("laptop", art.lid.deck_start, art.layer("laptop").len());
                assert!(frame < index(deck).unwrap());
            }
            (
                dashboard.laptop_closed,
                painted(SpriteKey::LaptopScreen),
                painted(SpriteKey::Layer("brake")),
            )
        };
        let (_, open, pedals) = frame(None);
        assert!(pedals.is_none());
        assert!(!frame(Some(pos2(480., 980.))).0);
        link.terminal().feed(b"before ");
        assert!(frame(Some(pos2(480., 850.))).0);
        let mut folded = false;
        for _ in 0..40 {
            let (_, lid, _) = frame(None);
            folded |= lid.is_some_and(|r| r.height() < open.unwrap().height());
        }
        assert!(folded);
        let (closed, lid, pedals) = frame(None);
        assert!(closed && lid.is_none() && pedals.is_some());
        link.terminal().feed(b"during");
        assert!(!frame(Some(pos2(480., 1495.))).0);
        for _ in 0..40 {
            frame(None);
        }
        assert_eq!(frame(None).1, open);
        assert!(link.terminal().screen().contents().contains("before during"));
    }

    #[test]
    fn a_refused_drag_keeps_the_lever_in_park() {
        let ctx = egui::Context::default();
        let now = Instant::now();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(1344., 756.));
        let mut dashboard = Dashboard::new(&ctx, false);
        let mut vehicle = Bsi::default();
        let (tx, _) = crate::events::channel();
        let displays = Displays { touchscreen: None, cluster_map: None };
        let mut frame = |vehicle: &Bsi, events| {
            let raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let mut shift = None;
            let out = crate::ui::test_frame(&ctx, raw, |ui| {
                shift = match dashboard
                    .show(ui, screen, &displays, vehicle, None, &tx, None, now)
                    .as_slice()
                {
                    [Command::Shift(gear)] => Some(*gear),
                    [] => None,
                    other => panic!("unexpected inputs {other:?}"),
                };
            });
            let gear = vehicle.dynamics().inputs().gear_selector;
            let texture = dashboard.sprites.texture_id(&SpriteKey::Lever(gear, 0)).unwrap();
            assert!(painted_mesh_rect(&out.shapes, texture).is_some());
            shift
        };
        vehicle.switch_ignition(false, now);
        frame(&vehicle, vec![]);
        let fit = Fit::cockpit(screen, 1.);
        let tip = fit.pos(pos2(792., 44.));
        let reverse = fit.pos(pos2(834., 72.));
        let shift = frame(
            &vehicle,
            vec![
                Event::PointerMoved(tip),
                primary_button(tip, true),
                Event::PointerMoved(reverse),
                primary_button(reverse, false),
            ],
        );
        assert_eq!(shift, Some(GearSelector::Reverse));
        assert!(vehicle.shift(shift.unwrap()).is_err());
        assert_eq!(vehicle.dynamics().inputs().gear_selector, GearSelector::Park);
        assert_eq!(frame(&vehicle, vec![]), None);
    }

    fn thumbwheel_frame(
        ctx: &egui::Context,
        dashboard: &mut Dashboard,
        screen: Rect,
        events: Vec<Event>,
        overlay: Option<Rect>,
    ) -> Vec<InputEvent> {
        cockpit_frame(ctx, dashboard, screen, events, overlay).0
    }

    pub(super) fn primary_button(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn wheel_event(unit: MouseWheelUnit, dy: f32) -> Event {
        Event::MouseWheel {
            unit,
            delta: egui::vec2(0.0, dy),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
            source: egui::MouseWheelSource::Wheel,
        }
    }

    /// All four steering-wheel thumbwheels (left and right pods): wheel-kit coordinates, push key,
    /// and expected upward scroll event from rest.
    fn all_thumbwheels() -> [(crate::events::WheelButton, InputEvent, (f32, f32)); 4] {
        use crate::events::{LimitCruise, Rotary, WheelButton};
        [
            (
                WheelButton::LimitCruisePush,
                InputEvent::LimitCruise(LimitCruise::Limit),
                (325.0, 562.0),
            ),
            (
                WheelButton::ModeOk,
                InputEvent::Rotate { rotary: Rotary::Mode, steps: 1 },
                (348.0, 747.0),
            ),
            (
                WheelButton::AudioOk,
                InputEvent::Rotate { rotary: Rotary::Audio, steps: 1 },
                (875.0, 562.0),
            ),
            (
                WheelButton::MenuOk,
                InputEvent::Rotate { rotary: Rotary::Menu, steps: 1 },
                (852.0, 747.0),
            ),
        ]
    }

    fn wheel_window_pos(fit: &Fit, (x, y): (f32, f32)) -> Pos2 {
        fit.pos(pos2(0.98 * x - 40.0, 0.98 * y - 61.76))
    }

    fn push_click(button: crate::events::WheelButton) -> [InputEvent; 2] {
        [
            InputEvent::Key { key: Key::Wheel(button), action: KeyAction::Press },
            InputEvent::Key { key: Key::Wheel(button), action: KeyAction::Release },
        ]
    }

    #[test]
    fn a_visible_unfocused_window_still_takes_hover_and_scroll() {
        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(1344., 756.));
        let fit = Fit::cockpit(screen, 1.);
        let (_, expected, coords) = all_thumbwheels()[1];
        let p = wheel_window_pos(&fit, coords);
        let (tx, rx) = crate::events::channel();
        let raw = egui::RawInput {
            focused: false,
            screen_rect: Some(screen),
            events: vec![
                Event::PointerMoved(p),
                primary_button(p, true),
                wheel_event(MouseWheelUnit::Line, 1.),
            ],
            ..Default::default()
        };
        crate::ui::test_frame(&ctx, raw, |ui| {
            let (hover, _) =
                dashboard.pointer(ui, &fit, None, &tx, Default::default(), Instant::now());
            assert_eq!(hover, Some(fit.scene(p)));
        });
        assert!(!dashboard.controls.has_capture());
        assert_eq!(rx.drain().collect::<Vec<_>>(), [expected]);
    }

    #[test]
    fn thumbwheel_press_release_sends_press_only_on_mouse_up() {
        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, true);
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let fit = Fit::cockpit(screen, 1.0);
        for (button, _, coords) in all_thumbwheels() {
            let pos = wheel_window_pos(&fit, coords);
            assert!(
                thumbwheel_frame(
                    &ctx,
                    &mut dashboard,
                    screen,
                    vec![Event::PointerMoved(pos)],
                    None
                )
                .is_empty()
            );
            assert!(
                thumbwheel_frame(
                    &ctx,
                    &mut dashboard,
                    screen,
                    vec![primary_button(pos, true)],
                    None,
                )
                .is_empty(),
                "{button:?}: must not send press on mouse-down"
            );
            let got = thumbwheel_frame(
                &ctx,
                &mut dashboard,
                screen,
                vec![primary_button(pos, false)],
                None,
            );
            assert_eq!(got, push_click(button), "{button:?}");
        }
    }

    #[test]
    fn thumbwheel_press_scroll_release_sends_only_scroll_steps() {
        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, true);
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let fit = Fit::cockpit(screen, 1.0);
        for (button, expected_scroll, coords) in all_thumbwheels() {
            let pos = wheel_window_pos(&fit, coords);
            assert!(
                thumbwheel_frame(
                    &ctx,
                    &mut dashboard,
                    screen,
                    vec![Event::PointerMoved(pos)],
                    None
                )
                .is_empty()
            );
            assert!(
                thumbwheel_frame(
                    &ctx,
                    &mut dashboard,
                    screen,
                    vec![primary_button(pos, true)],
                    None,
                )
                .is_empty()
            );
            let scrolled = thumbwheel_frame(
                &ctx,
                &mut dashboard,
                screen,
                vec![wheel_event(MouseWheelUnit::Line, 1.0)],
                None,
            );
            assert_eq!(scrolled, [expected_scroll], "{button:?}");
            assert!(
                thumbwheel_frame(
                    &ctx,
                    &mut dashboard,
                    screen,
                    vec![primary_button(pos, false)],
                    None,
                )
                .is_empty(),
                "{button:?}: mouse-up after scrolling while held must not send a press"
            );

            // A subsequent normal click on the same thumbwheel still sends its press.
            assert!(
                thumbwheel_frame(
                    &ctx,
                    &mut dashboard,
                    screen,
                    vec![primary_button(pos, true)],
                    None,
                )
                .is_empty()
            );
            let clicked = thumbwheel_frame(
                &ctx,
                &mut dashboard,
                screen,
                vec![primary_button(pos, false)],
                None,
            );
            assert_eq!(clicked, push_click(button), "{button:?}: click after scroll-cancel");

            // Point-unit (touchpad) scroll in the same frame as press/release cancels push too.
            let same_frame = thumbwheel_frame(
                &ctx,
                &mut dashboard,
                screen,
                vec![
                    primary_button(pos, true),
                    wheel_event(MouseWheelUnit::Point, -POINTS_PER_STEP),
                    primary_button(pos, false),
                ],
                None,
            );
            assert_eq!(same_frame.len(), 1, "{button:?}: single-frame press+scroll+release");
            assert!(
                !matches!(same_frame[0], InputEvent::Key { .. }),
                "{button:?}: must not emit push key"
            );

            // A normal scroll before pressing does not suppress a later click.
            let _ = thumbwheel_frame(
                &ctx,
                &mut dashboard,
                screen,
                vec![wheel_event(MouseWheelUnit::Line, -1.0)],
                None,
            );
            let clicked = thumbwheel_frame(
                &ctx,
                &mut dashboard,
                screen,
                vec![primary_button(pos, true), primary_button(pos, false)],
                None,
            );
            assert_eq!(clicked, push_click(button), "{button:?}: click after prior scroll");
        }
    }

    #[test]
    fn thumbwheel_press_drag_out_release_sends_nothing() {
        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, true);
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let fit = Fit::cockpit(screen, 1.0);
        for (button, _, (x, y)) in all_thumbwheels() {
            let pos = wheel_window_pos(&fit, (x, y));
            let dragged_out = wheel_window_pos(&fit, (x + 120.0, y));

            // Drag sideways off the thumbwheel and release outside -> sends nothing.
            assert!(
                thumbwheel_frame(
                    &ctx,
                    &mut dashboard,
                    screen,
                    vec![Event::PointerMoved(pos)],
                    None
                )
                .is_empty()
            );
            assert!(
                thumbwheel_frame(
                    &ctx,
                    &mut dashboard,
                    screen,
                    vec![primary_button(pos, true)],
                    None,
                )
                .is_empty()
            );
            assert!(
                thumbwheel_frame(
                    &ctx,
                    &mut dashboard,
                    screen,
                    vec![Event::PointerMoved(dragged_out)],
                    None,
                )
                .is_empty()
            );
            assert!(
                thumbwheel_frame(
                    &ctx,
                    &mut dashboard,
                    screen,
                    vec![primary_button(dragged_out, false)],
                    None,
                )
                .is_empty(),
                "{button:?}: releasing outside thumbwheel must cancel"
            );

            // Releasing while a foreground overlay covers the thumbwheel cancels via `ours(pos)`.
            let cover = Rect::from_center_size(pos, Vec2::splat(60.0));
            assert!(
                thumbwheel_frame(
                    &ctx,
                    &mut dashboard,
                    screen,
                    vec![Event::PointerMoved(pos), primary_button(pos, true)],
                    None,
                )
                .is_empty()
            );
            // Draw the foreground overlay past its initial sizing pass so `ctx.layer_id_at` sees it.
            for _ in 0..2 {
                assert!(
                    thumbwheel_frame(&ctx, &mut dashboard, screen, vec![], Some(cover)).is_empty()
                );
            }
            assert!(
                thumbwheel_frame(
                    &ctx,
                    &mut dashboard,
                    screen,
                    vec![primary_button(pos, false)],
                    Some(cover),
                )
                .is_empty(),
                "{button:?}: releasing over an overlay must cancel"
            );
        }
    }

    #[test]
    fn driver_assist_button_cycles_acc_distance_across_navigation_fahrhilfen_and_personal() {
        use crate::events::{KeyAction, WheelButton};
        use nac_vuc::can::Language;
        use std::time::Duration;

        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, false);
        let mut vehicle = Bsi::default();
        vehicle.set_ignition(true);
        let displays = Displays { touchscreen: None, cluster_map: None };
        let (input, _rx) = crate::events::channel();
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let t0 = Instant::now();
        let acc_press = InputEvent::Key {
            key: Key::Wheel(WheelButton::DriverAssist),
            action: KeyAction::Press,
        };

        let draw_texts = |dashboard: &mut Dashboard, vehicle: &Bsi, at: Instant| {
            let out = crate::ui::test_frame(
                &ctx,
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    dashboard.show(ui, screen, &displays, vehicle, None, &input, None, at);
                },
            );
            collect_painted_shapes(&out.shapes).0
        };

        dashboard.motion.observe(UpperDisplay::Cluster, t0);
        assert_eq!(dashboard.motion.acc_distance(), motion::AccDistance::Normal);

        // 1. In Navigation (German): press 1 -> Nah, press 2 -> Weit, press 3 -> Normal via SplitAcc
        //    (German Normal preserves the SVG outline for "Normal", while Nah/Weit draw Questrial).
        for (idx, (expected_dist, expected_text)) in [
            (motion::AccDistance::Near, Some("Nah")),
            (motion::AccDistance::Far, Some("Weit")),
            (motion::AccDistance::Normal, None),
        ]
        .into_iter()
        .enumerate()
        {
            let at = t0 + Duration::from_millis(50 * (idx as u64 + 1));
            assert!(dashboard.apply_input(&acc_press, &vehicle, at));
            assert_eq!(dashboard.motion.acc_distance(), expected_dist);
            let texts = draw_texts(&mut dashboard, &vehicle, at);
            assert!(
                texts.iter().any(|t| t == "Abstandsregelung"),
                "German SplitAcc must display Abstandsregelung: {texts:?}"
            );
            if let Some(label) = expected_text {
                assert!(
                    texts.iter().any(|t| t == label),
                    "press {} must display {label}: {texts:?}",
                    idx + 1
                );
            }
        }

        // Auto-dismisses after 4 s.
        let t_expired = t0 + Duration::from_millis(200) + motion::ACC_CALLOUT_DURATION;
        let after = draw_texts(&mut dashboard, &vehicle, t_expired);
        assert!(!after.iter().any(|t| t == "Abstandsregelung"));

        // 2. Switch to English and Fahrhilfen: press -> Near renders "Distance control" + "Near".
        vehicle.set_language(Language::English);
        let t_mode = t_expired + Duration::from_millis(10);
        assert!(dashboard.apply_input(
            &InputEvent::Rotate { rotary: crate::events::Rotary::Mode, steps: 1 },
            &vehicle,
            t_mode,
        ));
        assert!(dashboard.apply_input(
            &InputEvent::Rotate { rotary: crate::events::Rotary::Mode, steps: -1 },
            &vehicle,
            t_mode + Duration::from_millis(10),
        ));
        assert!(dashboard.apply_input(
            &InputEvent::Key { key: Key::Wheel(WheelButton::ModeOk), action: KeyAction::Press },
            &vehicle,
            t_mode + Duration::from_millis(20),
        ));
        let t_assist = t_mode + Duration::from_millis(20) + motion::timing::CHANGE_DURATION;
        assert!(dashboard.apply_input(&acc_press, &vehicle, t_assist));
        let en_texts = draw_texts(&mut dashboard, &vehicle, t_assist);
        assert!(en_texts.iter().any(|t| t == "Distance control"));
        assert!(en_texts.iter().any(|t| t == "Near"));
    }

    #[test]
    fn steering_wheel_cruise_and_limiter_drive_regulation_art_independent_of_speed_limit() {
        use crate::bsi::{RegulationMode, RegulationStatus};
        use crate::events::{LimitCruise, WheelButton};

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let (input, _) = crate::events::channel();
        let displays = Displays { touchscreen: None, cluster_map: None };
        let t0 = Instant::now();
        let mut vehicle = Bsi::default();
        vehicle.set_ignition(true);
        let mut dashboard = Dashboard::new(&ctx, false);

        let draw = |dashboard: &mut Dashboard, vehicle: &Bsi, at: Instant| {
            let mut out = crate::ui::test_frame(
                &ctx,
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    dashboard.show(ui, screen, &displays, vehicle, None, &input, None, at);
                },
            );
            out.textures_delta.clear();
            let (texts, _) = collect_painted_shapes(&out.shapes);
            assert!(!texts.iter().any(|t| t.contains('\u{fffd}')), "missing glyph: {texts:?}");
        };

        // At Off (0): no regulation sprite, static `cl-cruise` never drawn, `cl-speed-limit` shown.
        draw(&mut dashboard, &vehicle, t0);
        assert!(!dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Regulation(_))));
        assert!(!dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Layer("cl-cruise"))));
        assert!(dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Layer("cl-speed-limit"))));

        // Step through all 6 recipes via real wheel events routed through Bsi.
        let steps: &[(InputEvent, RegulationDisplay)] = &[
            (
                InputEvent::LimitCruise(LimitCruise::Cruise),
                RegulationDisplay {
                    mode: RegulationMode::Cruise,
                    status: RegulationStatus::Selected,
                },
            ),
            (
                InputEvent::Key {
                    key: Key::Wheel(WheelButton::CruisePlus),
                    action: KeyAction::Press,
                },
                RegulationDisplay {
                    mode: RegulationMode::Cruise,
                    status: RegulationStatus::Active(40),
                },
            ),
            (
                InputEvent::Key {
                    key: Key::Wheel(WheelButton::CruisePause),
                    action: KeyAction::Press,
                },
                RegulationDisplay {
                    mode: RegulationMode::Cruise,
                    status: RegulationStatus::Paused(40),
                },
            ),
            (
                InputEvent::LimitCruise(LimitCruise::Limit),
                RegulationDisplay {
                    mode: RegulationMode::Limit,
                    status: RegulationStatus::Selected,
                },
            ),
            (
                InputEvent::Key {
                    key: Key::Wheel(WheelButton::CruiseMemory),
                    action: KeyAction::Press,
                },
                RegulationDisplay {
                    mode: RegulationMode::Limit,
                    status: RegulationStatus::Active(30),
                },
            ),
            (
                InputEvent::Key {
                    key: Key::Wheel(WheelButton::CruisePause),
                    action: KeyAction::Press,
                },
                RegulationDisplay {
                    mode: RegulationMode::Limit,
                    status: RegulationStatus::Paused(30),
                },
            ),
        ];

        for (i, (event, expected)) in steps.iter().enumerate() {
            let at = t0 + Duration::from_millis(20 * (i as u64 + 1));
            vehicle.apply(event, at);
            assert_eq!(vehicle.regulation().display(), Some(*expected));
            draw(&mut dashboard, &vehicle, at);
            let reg_keys: Vec<_> = dashboard
                .sprites
                .keys()
                .filter(|k| matches!(k, SpriteKey::Regulation(_)))
                .collect();
            assert_eq!(
                reg_keys,
                vec![&SpriteKey::Regulation(*expected)],
                "expected exactly one cached regulation sprite for {expected:?}"
            );
            assert!(
                !dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Layer("cl-cruise"))),
                "static cl-cruise must stay replaced"
            );
            assert!(
                dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Layer("cl-speed-limit"))),
                "cl-speed-limit must remain independent"
            );
        }

        // Switching back to 0 evicts the regulation sprite from the cache immediately.
        vehicle.apply(&InputEvent::LimitCruise(LimitCruise::Off), t0 + Duration::from_millis(200));
        assert_eq!(vehicle.regulation().display(), None);
        draw(&mut dashboard, &vehicle, t0 + Duration::from_millis(200));
        assert!(!dashboard.sprites.keys().any(|k| matches!(k, SpriteKey::Regulation(_))));
    }

    /// Returns the window-space bounding rectangle of the painted mesh using `texture`, if drawn.
    fn painted_mesh_rect(
        shapes: &[egui::epaint::ClippedShape],
        texture: TextureId,
    ) -> Option<Rect> {
        fn find(shape: &egui::Shape, texture: TextureId) -> Option<Rect> {
            match shape {
                egui::Shape::Mesh(mesh) if mesh.texture_id == texture => Some(mesh.calc_bounds()),
                egui::Shape::Vec(list) => list.iter().find_map(|s| find(s, texture)),
                _ => None,
            }
        }
        shapes.iter().find_map(|c| find(&c.shape, texture))
    }

    #[test]
    fn start_stop_pressed_pose_renders_inward_without_extra_scaling_through_test_frame() {
        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, false);
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let fit = Fit::cockpit(screen, 1.0);
        let start = artwork().controls.iter().find(|c| c.id == "hu-start").unwrap();
        let art::Area::Ellipse { center, .. } = start.area else {
            panic!("expected elliptical START/STOP hit area");
        };
        let pos = fit.pos(center);

        // 1. Resting frame paints `hu-start-rest` at the unmodified scene bounds.
        let (ev_rest, out_rest) =
            cockpit_frame(&ctx, &mut dashboard, screen, vec![Event::PointerMoved(pos)], None);
        assert!(ev_rest.is_empty());
        let rest_tex = dashboard
            .sprites
            .texture_id(&SpriteKey::Pose("hu-start-rest"))
            .expect("hu-start-rest cached");
        let rest_rect = painted_mesh_rect(&out_rest.shapes, rest_tex).expect("hu-start-rest drawn");

        // 2. Pressing START/STOP emits KeyAction::Press and paints `hu-start-pressed` at the same
        //    fixed bezel position (receding concentrically inside the dark socket, no extra scale).
        let (ev_press, out_press) =
            cockpit_frame(&ctx, &mut dashboard, screen, vec![primary_button(pos, true)], None);
        assert_eq!(
            ev_press,
            [InputEvent::Key { key: Key::Panel(PanelKey::StartStop), action: KeyAction::Press }]
        );
        let pressed_tex = dashboard
            .sprites
            .texture_id(&SpriteKey::Pose("hu-start-pressed"))
            .expect("hu-start-pressed cached");
        let pressed_rect =
            painted_mesh_rect(&out_press.shapes, pressed_tex).expect("hu-start-pressed drawn");
        assert!(
            painted_mesh_rect(&out_press.shapes, rest_tex).is_none(),
            "pressed pose must substitute hu-start-rest rather than drawing both"
        );
        assert!(
            pressed_rect.center().distance(rest_rect.center()) < 1.5
                && (pressed_rect.width() - rest_rect.width()).abs() < 2.0
                && (pressed_rect.height() - rest_rect.height()).abs() < 2.0,
            "bezel stays fixed on press: rest={rest_rect:?}, pressed={pressed_rect:?}"
        );

        // 3. Releasing emits KeyAction::Release and restores `hu-start-rest`.
        let (ev_rel, out_rel) =
            cockpit_frame(&ctx, &mut dashboard, screen, vec![primary_button(pos, false)], None);
        assert_eq!(
            ev_rel,
            [InputEvent::Key { key: Key::Panel(PanelKey::StartStop), action: KeyAction::Release }]
        );
        assert!(painted_mesh_rect(&out_rel.shapes, rest_tex).is_some());
        assert!(painted_mesh_rect(&out_rel.shapes, pressed_tex).is_none());
    }

    #[test]
    fn volume_knob_pressed_and_press_and_turn_rotate_about_push_pivot_through_test_frame() {
        use crate::events::Rotary;

        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, false);
        let art = artwork();
        // Keep texture sides below headless egui's 2048 px cap while retaining crisp resolution.
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let fit = Fit::cockpit(screen, 1.0);
        let knob = art.controls.iter().find(|c| c.id == "hu-volume").unwrap();
        let cap = knob.rotating_cap.as_ref().expect("hu-volume rotating cap");
        let art::Area::Ellipse { center, radii } = knob.area else {
            panic!("expected elliptical volume-knob hit area");
        };
        let cap_pos = fit.pos(center);
        let rim_pos = fit.pos(center + egui::vec2(radii.x * 0.85, 0.0));

        // 1. Initial idle frame: `hu-volume-free-0` pose body + unrotated cap symbol (step 0).
        let (ev_idle, out_idle) =
            cockpit_frame(&ctx, &mut dashboard, screen, vec![Event::PointerMoved(cap_pos)], None);
        assert!(ev_idle.is_empty());
        let free0_body = dashboard
            .sprites
            .texture_id(&SpriteKey::Pose("hu-volume-free-0"))
            .expect("free-0 pose");
        let cap0_tex = dashboard
            .sprites
            .texture_id(&SpriteKey::ControlCap("hu-volume", 0))
            .expect("cap step 0");
        assert!(painted_mesh_rect(&out_idle.shapes, free0_body).is_some());
        let free0_cap_rect = painted_mesh_rect(&out_idle.shapes, cap0_tex).expect("cap 0 drawn");

        // 2. Press center cap: emits Power press, switches to `hu-volume-push-0` and shifts the
        //    shared cap sprite by `push_offset` (-6, -1) with zero double-translation.
        let (ev_press, out_press) =
            cockpit_frame(&ctx, &mut dashboard, screen, vec![primary_button(cap_pos, true)], None);
        assert_eq!(
            ev_press,
            [InputEvent::Key { key: Key::Panel(PanelKey::Power), action: KeyAction::Press }]
        );
        let push0_body = dashboard
            .sprites
            .texture_id(&SpriteKey::Pose("hu-volume-push-0"))
            .expect("push-0 pose");
        assert!(painted_mesh_rect(&out_press.shapes, push0_body).is_some());
        assert!(painted_mesh_rect(&out_press.shapes, free0_body).is_none());
        let push0_cap_rect = painted_mesh_rect(&out_press.shapes, cap0_tex).expect("cap 0 drawn");
        let push0_delta = fit.scene(push0_cap_rect.center()) - fit.scene(free0_cap_rect.center());
        assert!(
            (push0_delta - cap.push_offset()).length() < 1e-2,
            "push-0 cap delta {push0_delta:?} must match baked (-6, -1), no double shift"
        );

        // 3. Press-and-turn clockwise 40 steps (5 full grip wraps = 180°, phase 0) while keeping
        //    the cap held: knob stays pressed, emits Rotate, and centers on `pushPivot`.
        let (ev_cw, out_cw) = cockpit_frame(
            &ctx,
            &mut dashboard,
            screen,
            vec![wheel_event(MouseWheelUnit::Line, 40.0)],
            None,
        );
        assert_eq!(ev_cw, [InputEvent::Rotate { rotary: Rotary::VolumeKnob, steps: 40 }]);
        assert!(dashboard.controls.is_held(Key::Panel(PanelKey::Power)));
        let cap40_tex = dashboard
            .sprites
            .texture_id(&SpriteKey::ControlCap("hu-volume", 40))
            .expect("cap step 40");
        let push_180_rect = painted_mesh_rect(&out_cw.shapes, cap40_tex).expect("cap 40 drawn");
        let push_180_center = fit.scene(push_180_rect.center());
        assert!(
            push_180_center.distance(cap.push_pivot()) < 2.0,
            "held 180° cap center {push_180_center:?} must stay at pushPivot {:?}",
            cap.push_pivot()
        );

        // 4. Release cap at step 40: emits Power release, switches to `hu-volume-free-0` and
        //    reuses the exact same cap texture now centered on `pivot`.
        let (ev_rel, out_rel) =
            cockpit_frame(&ctx, &mut dashboard, screen, vec![primary_button(cap_pos, false)], None);
        assert_eq!(
            ev_rel,
            [InputEvent::Key { key: Key::Panel(PanelKey::Power), action: KeyAction::Release }]
        );
        assert!(!dashboard.controls.is_held(Key::Panel(PanelKey::Power)));
        let free_180_rect = painted_mesh_rect(&out_rel.shapes, cap40_tex).expect("cap 40 drawn");
        let free_180_center = fit.scene(free_180_rect.center());
        assert!(
            free_180_center.distance(cap.pivot()) < 2.0,
            "released 180° cap center {free_180_center:?} must sit at pivot {:?}",
            cap.pivot()
        );
        let half_turn_delta = push_180_center - free_180_center;
        assert!(
            (half_turn_delta - cap.push_offset()).length() < 1e-2,
            "180° held-vs-free delta {half_turn_delta:?} must stay (-6, -1), proving pushPivot"
        );

        // 5. Press-and-turn counterclockwise across zero (step 40 -> step -3: phase 5, cap step 77)
        //    while held, then verify rim drag while released preserves cumulative angle.
        let (ev_ccw, out_ccw) = cockpit_frame(
            &ctx,
            &mut dashboard,
            screen,
            vec![primary_button(cap_pos, true), wheel_event(MouseWheelUnit::Line, -43.0)],
            None,
        );
        assert_eq!(
            ev_ccw,
            [
                InputEvent::Key { key: Key::Panel(PanelKey::Power), action: KeyAction::Press },
                InputEvent::Rotate { rotary: Rotary::VolumeKnob, steps: -43 },
            ]
        );
        let push5_body = dashboard
            .sprites
            .texture_id(&SpriteKey::Pose("hu-volume-push-5"))
            .expect("push-5 pose");
        let cap77_tex = dashboard
            .sprites
            .texture_id(&SpriteKey::ControlCap("hu-volume", 77))
            .expect("cap step 77");
        assert!(painted_mesh_rect(&out_ccw.shapes, push5_body).is_some());
        assert!(painted_mesh_rect(&out_ccw.shapes, cap77_tex).is_some());

        // Release, then drag outer rim upward by 1 step (step -3 -> -2: phase 6, cap step 78).
        let drag_step_win = 25.0 * fit.scale();
        let (ev_drag, out_drag) = cockpit_frame(
            &ctx,
            &mut dashboard,
            screen,
            vec![
                primary_button(cap_pos, false),
                Event::PointerMoved(rim_pos),
                primary_button(rim_pos, true),
                Event::PointerMoved(rim_pos - egui::vec2(0.0, drag_step_win)),
                primary_button(rim_pos - egui::vec2(0.0, drag_step_win), false),
            ],
            None,
        );
        assert_eq!(
            ev_drag,
            [
                InputEvent::Key { key: Key::Panel(PanelKey::Power), action: KeyAction::Release },
                InputEvent::Rotate { rotary: Rotary::VolumeKnob, steps: 1 },
            ]
        );
        let free6_body = dashboard
            .sprites
            .texture_id(&SpriteKey::Pose("hu-volume-free-6"))
            .expect("free-6 pose");
        let cap78_tex = dashboard
            .sprites
            .texture_id(&SpriteKey::ControlCap("hu-volume", 78))
            .expect("cap step 78");
        assert!(painted_mesh_rect(&out_drag.shapes, free6_body).is_some());
        assert!(painted_mesh_rect(&out_drag.shapes, cap78_tex).is_some());
    }

    #[test]
    fn volume_knob_cycles_all_eight_push_phases_through_test_frame() {
        use crate::events::Rotary;

        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, false);
        let art = artwork();
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let fit = Fit::cockpit(screen, 1.0);
        let knob = art.controls.iter().find(|c| c.id == "hu-volume").unwrap();
        let cap = knob.rotating_cap.as_ref().expect("hu-volume rotating cap");
        let art::Area::Ellipse { center, .. } = knob.area else {
            panic!("expected elliptical volume-knob hit area");
        };
        let cap_pos = fit.pos(center);

        // Hold the center cap and step clockwise across all eight push poses (push-1..push-7,
        // wrapping to push-0 on step 8), verifying every push pose and pushPivot cap placement.
        let (ev_down, _) = cockpit_frame(
            &ctx,
            &mut dashboard,
            screen,
            vec![Event::PointerMoved(cap_pos), primary_button(cap_pos, true)],
            None,
        );
        assert_eq!(
            ev_down,
            [InputEvent::Key { key: Key::Panel(PanelKey::Power), action: KeyAction::Press }]
        );
        for step in 1..=i32::from(art::PHASES) {
            let (ev, out) = cockpit_frame(
                &ctx,
                &mut dashboard,
                screen,
                vec![wheel_event(MouseWheelUnit::Line, 1.0)],
                None,
            );
            assert_eq!(ev, [InputEvent::Rotate { rotary: Rotary::VolumeKnob, steps: 1 }]);
            assert!(dashboard.controls.is_held(Key::Panel(PanelKey::Power)));
            let expected_layer = knob.layer(art::Pose::turned(true, step));
            let body_tex = dashboard
                .sprites
                .texture_id(&SpriteKey::Pose(expected_layer))
                .unwrap_or_else(|| panic!("missing pose sprite {expected_layer}"));
            let cap_tex = dashboard
                .sprites
                .texture_id(&SpriteKey::ControlCap("hu-volume", step as u16))
                .unwrap_or_else(|| panic!("missing cap sprite for step {step}"));
            assert!(
                painted_mesh_rect(&out.shapes, body_tex).is_some(),
                "step {step}: {expected_layer} must be painted"
            );
            let cap_rect = painted_mesh_rect(&out.shapes, cap_tex)
                .unwrap_or_else(|| panic!("step {step}: cap must be painted"));
            assert!(
                fit.scene(cap_rect.center()).distance(cap.push_pivot()) < 2.0,
                "step {step}: pushed cap center {:?} must stay on pushPivot {:?}",
                fit.scene(cap_rect.center()),
                cap.push_pivot()
            );
        }
    }

    #[test]
    fn held_buttons_send_down_stay_held_and_release_on_up_focus_loss_minimize_or_console_enlarge() {
        let ctx = egui::Context::default();
        let mut dashboard = Dashboard::new(&ctx, true);
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let fit = Fit::cockpit(screen, 1.0);
        let media_pos = fit.pos(
            dashboard.layout.keys.iter().find(|k| k.key == PanelKey::Media).unwrap().area.center(),
        );
        let media = Key::Panel(PanelKey::Media);

        // 1. Mouse-down sends Press, idle frame keeps key held, mouse-up sends Release.
        let (down, _) = cockpit_frame(
            &ctx,
            &mut dashboard,
            screen,
            vec![Event::PointerMoved(media_pos), primary_button(media_pos, true)],
            None,
        );
        assert_eq!(down, [InputEvent::Key { key: media, action: KeyAction::Press }]);
        assert!(dashboard.controls.is_held(media));
        let (held, _) = cockpit_frame(&ctx, &mut dashboard, screen, Vec::new(), None);
        assert!(held.is_empty());
        assert!(dashboard.controls.is_held(media));
        let (up, _) = cockpit_frame(
            &ctx,
            &mut dashboard,
            screen,
            vec![primary_button(media_pos, false)],
            None,
        );
        assert_eq!(up, [InputEvent::Key { key: media, action: KeyAction::Release }]);
        assert!(!dashboard.controls.is_held(media));

        // 2. Focus loss releases a held button.
        let (down, _) = cockpit_frame(
            &ctx,
            &mut dashboard,
            screen,
            vec![Event::PointerMoved(media_pos), primary_button(media_pos, true)],
            None,
        );
        assert_eq!(down, [InputEvent::Key { key: media, action: KeyAction::Press }]);
        let (lost, _) =
            cockpit_frame(&ctx, &mut dashboard, screen, vec![Event::WindowFocused(false)], None);
        assert_eq!(lost, [InputEvent::Key { key: media, action: KeyAction::Release }]);
        assert!(!dashboard.controls.is_held(media));

        // 2b. OS touch cancellation releases a held button.
        let (down, _) = cockpit_frame(
            &ctx,
            &mut dashboard,
            screen,
            vec![Event::PointerMoved(media_pos), primary_button(media_pos, true)],
            None,
        );
        assert_eq!(down, [InputEvent::Key { key: media, action: KeyAction::Press }]);
        let (cancelled, _) = cockpit_frame(
            &ctx,
            &mut dashboard,
            screen,
            vec![Event::Touch {
                device_id: egui::TouchDeviceId(0),
                id: egui::TouchId(0),
                phase: egui::TouchPhase::Cancel,
                pos: media_pos,
                force: None,
            }],
            None,
        );
        assert_eq!(cancelled, [InputEvent::Key { key: media, action: KeyAction::Release }]);
        assert!(!dashboard.controls.is_held(media));

        // 3. Minimizing the window (zero rect) releases a held button.
        let (down, _) = cockpit_frame(
            &ctx,
            &mut dashboard,
            screen,
            vec![Event::PointerMoved(media_pos), primary_button(media_pos, true)],
            None,
        );
        assert_eq!(down, [InputEvent::Key { key: media, action: KeyAction::Press }]);
        let (minimized, _) = cockpit_frame(&ctx, &mut dashboard, Rect::ZERO, Vec::new(), None);
        assert_eq!(minimized, [InputEvent::Key { key: media, action: KeyAction::Release }]);
        assert!(!dashboard.controls.is_held(media));

        // 4. Enlarging the serial console over the cockpit releases a held button.
        let (down, _) = cockpit_frame(
            &ctx,
            &mut dashboard,
            screen,
            vec![Event::PointerMoved(media_pos), primary_button(media_pos, true)],
            None,
        );
        assert_eq!(down, [InputEvent::Key { key: media, action: KeyAction::Press }]);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let link = SerialLink::spawn(listener.local_addr().unwrap(), None, || {});
        dashboard.console_enlarged = true;
        let (tx, rx) = crate::events::channel();
        let vehicle = Bsi::default();
        let displays = Displays { touchscreen: None, cluster_map: None };
        let raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let _ = crate::ui::test_frame(&ctx, raw, |ui| {
            dashboard.show(ui, screen, &displays, &vehicle, None, &tx, Some(&link), Instant::now());
        });
        assert_eq!(
            rx.drain().collect::<Vec<_>>(),
            [InputEvent::Key { key: media, action: KeyAction::Release }]
        );
        assert!(!dashboard.controls.is_held(media));
        link.close();
    }

    #[test]
    fn parked_frame_keeps_original_scales_and_live_driving_draws_pointers_under_clipped_strips() {
        use motion::compose::{ClusterView, steady_cluster};
        use nac_vuc::can::DrivingTelemetry;

        let ctx = egui::Context::default();
        let art = artwork();
        let timing = &art.motion_timing;
        let screen = Rect::from_min_size(Pos2::ZERO, art.size);
        let fit = Fit::cockpit(screen, 1.0);
        let ops = steady_cluster(ClusterView::Anzeigen, Scene::default(), timing);
        let regulation = Bsi::default().regulation().display();

        let draw_anzeigen = |dashboard: &mut Dashboard, vehicle: &CarState| {
            let upper_ctx = upper::UpperContext {
                art,
                slots: &dashboard.cluster_slots,
                vehicle,
                cluster: None,
                palette: &dashboard.palette,
                map: None,
                acc_distance: motion::AccDistance::Normal,
                regulation,
            };
            crate::ui::test_frame(
                &ctx,
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    dashboard.sprites.begin(&ctx, &fit);
                    upper::draw(ui.painter(), &fit, &mut dashboard.sprites, &upper_ctx, &ops);
                },
            )
        };

        // Both parked defaults and live driving use the single moving-strip path, drawing fixed
        // pointers FIRST and clipping the moving strips to their exact JSON clip rects.
        let mut live_dash = Dashboard::new(&ctx, false);
        let find_mesh = |shapes: &[egui::epaint::ClippedShape], tex: TextureId| {
            shapes.iter().enumerate().find_map(|(idx, clipped)| {
                let egui::Shape::Mesh(mesh) = &clipped.shape else { return None };
                if mesh.texture_id != tex {
                    return None;
                }
                let mut bounds = Rect::NOTHING;
                for v in &mesh.vertices {
                    bounds.extend_with(v.pos);
                }
                Some((idx, clipped.clip_rect, bounds))
            })
        };

        let parked_car = CarState { ignition: nac_vuc::can::Ignition::On, ..Default::default() };
        let parked_out = draw_anzeigen(&mut live_dash, &parked_car);
        let parked_out_again = draw_anzeigen(&mut live_dash, &parked_car);
        assert_eq!(parked_out.shapes.len(), parked_out_again.shapes.len());

        let mut prev_speed_y = None;
        let mut prev_rpm_y = None;
        let base_telemetry = DrivingTelemetry::default();
        for (kmh, rpm) in [(0u16, 0u16), (0, 875), (90, 2000), (210, 5000)] {
            let live_car = CarState {
                ignition: nac_vuc::can::Ignition::On,
                speed: kmh * 100,
                driving: DrivingTelemetry { rpm, ..base_telemetry },
                ..Default::default()
            };
            let out = draw_anzeigen(&mut live_dash, &live_car);
            let speed_ptr = live_dash
                .sprites
                .texture_id(&SpriteKey::Layer("speed-pointer"))
                .expect("speed-pointer");
            let speed_strip =
                live_dash.sprites.texture_id(&SpriteKey::SpeedStrip).expect("speed-strip");
            let (s_ptr_idx, _, _) = find_mesh(&out.shapes, speed_ptr).expect("speed pointer mesh");
            let (s_strip_idx, s_clip, s_bounds) =
                find_mesh(&out.shapes, speed_strip).expect("speed strip mesh");
            assert!(s_ptr_idx < s_strip_idx, "speed-pointer must draw before speed-strip");
            assert_eq!(s_clip, fit.rect(art.motion_strips.kmh.clip));

            let rev_ptr = live_dash
                .sprites
                .texture_id(&SpriteKey::Layer("anzeigen-pointer"))
                .expect("anzeigen-pointer");
            let rev_strip = live_dash.sprites.texture_id(&SpriteKey::RevStrip).expect("rev-strip");
            let (r_ptr_idx, _, _) = find_mesh(&out.shapes, rev_ptr).expect("rev pointer mesh");
            let (r_strip_idx, r_clip, r_bounds) =
                find_mesh(&out.shapes, rev_strip).expect("rev strip mesh");
            assert!(r_ptr_idx < r_strip_idx, "anzeigen-pointer must draw before rev-strip");
            assert_eq!(r_clip, fit.rect(art.motion_strips.rpm.clip));

            if let Some(prev) = prev_speed_y
                && kmh > 0
            {
                assert!(s_bounds.min.y > prev, "higher speed must shift speed-strip downward");
            }
            if let Some(prev) = prev_rpm_y {
                assert!(r_bounds.min.y > prev, "higher RPM must shift rev-strip downward");
            }
            prev_speed_y = Some(s_bounds.min.y);
            prev_rpm_y = Some(r_bounds.min.y);
        }
    }
}
