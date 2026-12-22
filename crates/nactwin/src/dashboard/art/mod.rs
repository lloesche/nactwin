//! The cockpit's artwork (`assets/cockpit`), typed: layers of painted paths in one coordinate
//! system, the scene's 2688 × 1512 canvas, and the controls whose layers change with their
//! state.
//!
//! The scene draws the whole cockpit at rest. `gear-lever.json`
//! supplies the column selector poses and manual detent. The head unit's poses
//! replace its START/STOP and volume-knob layers, the steering-wheel kit replaces its steering
//! wheel (a base drawing plus one pose per control, drawn in the wheel's own coordinates and
//! placed by the scene's wheel matrix), `pre-start.json` supplies the alternate pre-start upper
//! display in scene coordinates, `cluster-motion.json` supplies the upper-cluster animation parts
//! and measured timing tables, `cluster-regulation.json` supplies the cruise-control and
//! speed-limiter recipes replacing `cl-cruise`, `personal-widgets.json` supplies the two
//! configurable slots, `personal-background.json` supplies their shared backdrop, and
//! `key-fob.json` draws the smart key fob above the backup reader slot. The optional telematics
//! box adds a roof panel.
//! Loading (`load`) maps the kit into scene coordinates, resolves every paint against its own
//! file's gradients and folds opacities into the paints, so what is left to draw is plain shapes.

mod format;
pub mod geometry;
mod load;
mod regulation;
mod text;

use std::collections::HashMap;
use std::sync::LazyLock;

use eframe::egui::{Color32, Pos2, Rect, Vec2, pos2};

pub use self::format::{Cap, FillRule, Join, MotionRecipe, RegulationRecipe};
pub(super) use self::format::{Detent, Positions};
use self::geometry::{Affine, Outline, Path};
use self::load::insert_layers;
pub(super) use self::load::parse_hex_rgb;
pub(super) use self::load::rect;
pub use self::regulation::RegulationArt;
pub use self::text::TextField;
use crate::dashboard::motion::timing::{BRICK_COLORS, Timing};

/// Layer IDs in the order of the single cached Personal backdrop.
pub(super) const PERSONAL_BACKGROUND: [&str; 3] =
    ["personal-field", "personal-tint", "personal-hatch"];

/// The speaker marking painted over the steering wheel's volume rocker.
pub(super) const VOLUME_EMBOSS: &str = "volume-emboss";
/// The scene layer the steering-wheel kit replaces.
const STEERING_WHEEL: &str = "steering-wheel";

/// The embedded artwork, read on first use.
pub fn artwork() -> &'static Artwork {
    static ARTWORK: LazyLock<Artwork> = LazyLock::new(|| {
        load::parse(load::EMBEDDED).expect("the embedded artwork is valid (tested)")
    });
    &ARTWORK
}

impl format::PersonalGeometry {
    /// The two slot rectangles in scene units, left to right.
    pub fn slot_rects(&self) -> [Rect; 2] {
        self.slots.map(rect)
    }

    /// The needle rotates clockwise from the zero position supplied by the artwork.
    pub fn needle_rotation(&self, rpm: f32) -> Affine {
        let degrees = rpm.clamp(0.0, self.rpm.max) * self.rpm.clockwise_degrees_per1000 / 1000.0;
        let [x, y] = self.rpm.pivot;
        Affine::rotation_around(pos2(x, y), degrees)
    }

    /// Top of a bottom-up temperature fill in scene units.
    pub fn fill_top(&self, fraction: f32) -> f32 {
        self.fills.bottom - (self.fills.bottom - self.fills.top) * fraction.clamp(0.0, 1.0)
    }
}

impl format::LightPoses {
    /// The overlay layer matching a button's `pressed` state.
    pub fn layer(&self, pressed: bool) -> &str {
        if pressed { &self.pressed } else { &self.rest }
    }
}

impl format::OverheadLights {
    /// All six overlay layer IDs referenced by `overhead.json`'s `lights` map.
    fn layer_ids(&self) -> [&str; 6] {
        [
            self.assistance.rest.as_str(),
            self.assistance.pressed.as_str(),
            self.sos.rest.as_str(),
            self.sos.pressed.as_str(),
            self.indicator.rest.as_str(),
            self.indicator.pressed.as_str(),
        ]
    }
}

/// Rotating cap symbol split off a rotary knob's pose layers at load time (`head-unit.json`
/// `powerRotation`).
///
/// Rendered about `pivot` and shifted by `push_offset` (`push_pivot - pivot`) while held via
/// `Sprites::draw_offset`, keeping both pivots exact with zero double-translation and sharing one
/// bounded set of `steps_per_turn` cached textures across released and pressed states.
#[derive(Clone, Debug)]
pub struct RotatingCap {
    symbol: Shape,
    pivot: Pos2,
    push_offset: Vec2,
    degrees_per_phase: f32,
    steps_per_turn: u16,
}

impl RotatingCap {
    /// Canonical orientation index in `0..steps_per_turn` for cumulative signed rotary `steps`.
    pub fn step_index(&self, steps: i32) -> u16 {
        steps.rem_euclid(i32::from(self.steps_per_turn)) as u16
    }

    /// Scene-space translation from `pivot` to `push_pivot` while held, or zero when released.
    pub fn offset(&self, pushed: bool) -> Vec2 {
        if pushed { self.push_offset } else { Vec2::ZERO }
    }

    /// The cap symbol rotated clockwise by `step × degrees_per_phase` about `pivot`.
    pub fn symbol_at(&self, step: u16) -> Shape {
        if step == 0 {
            return self.symbol.clone();
        }
        let degrees = f32::from(step) * self.degrees_per_phase;
        self.symbol.transformed(&Affine::rotation_around(self.pivot, degrees))
    }

    #[cfg(test)]
    pub(crate) fn pivot(&self) -> Pos2 {
        self.pivot
    }

    #[cfg(test)]
    pub(crate) fn push_pivot(&self) -> Pos2 {
        self.pivot + self.push_offset
    }

    #[cfg(test)]
    pub(crate) fn push_offset(&self) -> Vec2 {
        self.push_offset
    }

    #[cfg(test)]
    pub(crate) fn steps_per_turn(&self) -> u16 {
        self.steps_per_turn
    }
}

/// Validated moving scale strip from `cluster-motion.json`'s `strips` table.
#[derive(Clone, Debug, PartialEq)]
pub struct StripSpec {
    pub recipe: MotionRecipe,
    pub clip: Rect,
    pub pointer: String,
    pub pointer_y: f32,
    pub zero_y: f32,
    pub step: f32,
    pub pitch: f32,
    pub max: f32,
}

impl StripSpec {
    /// Vertical scene-unit translation placing `value` under `pointer_y`:
    /// `dy = (pointer_y - zero_y) + clamp(value, 0, max) * pitch / step`.
    pub fn offset_y(&self, value: f32) -> f32 {
        (self.pointer_y - self.zero_y) + value.clamp(0.0, self.max) * self.pitch / self.step
    }
}

/// Moving RPM and speed scale strips from `cluster-motion.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct MotionStrips {
    pub rpm: StripSpec,
    pub kmh: StripSpec,
}

/// The artwork, ready to draw.
#[derive(Debug)]
pub struct Artwork {
    /// The canvas, in scene units.
    pub size: Vec2,
    pub(super) lid: format::Lid,
    pub(super) footwell: Rect,
    pub(super) wheel_base: String,
    pub(super) lever: format::Drawing,
    layers: HashMap<String, Layer>,
    /// Slot-local layers from `personal-widgets.json`, kept in their own namespace because full-
    /// pane `cluster-motion.json` shares five `assist-*` layer IDs at different scene coordinates.
    personal_layers: HashMap<String, Layer>,
    /// The drawing, back to front: the scene's layers with the controls in their places.
    pub order: Vec<Item>,
    /// The alternate pre-start upper screen's layers in `pre-start.json`'s `drawOrder`.
    pub pre_start: Vec<String>,
    /// The Citroën welcome screen's layers in `pre-start.json`'s `welcomeOrder`.
    pub welcome_order: Vec<String>,
    /// Scene-space lettering boxes from `pre-start.json` (mapped via `localToScene`).
    pub pre_start_fields: HashMap<String, TextField>,
    /// The telematics box's roof panel, drawn over the scene where the car has the box: its
    /// base, then its buttons.
    pub overhead: Vec<Item>,
    /// The roof panel's posed lighting overlays (backlights and recessed SOS status LED).
    pub overhead_lights: format::OverheadLights,
    /// The controls with poses, as `Item::Control` names them.
    pub controls: Vec<Control>,
    /// The scene's hit boxes, by control.
    boxes: HashMap<String, Rect>,
    /// The LVDS screens and the laptop's terminal.
    pub navigation: Rect,
    pub touchscreen: Rect,
    pub console: Rect,
    /// Pivot, gauge limits and slot calibration in scene units.
    pub personal: format::PersonalGeometry,
    /// Ordered layers of each Personal widget.
    pub widgets: format::WidgetRecipes,
    /// Slot-local lettering by layer ID.
    pub widget_fields: HashMap<String, TextField>,
    /// Ordered scene-space recipes from `cluster-motion.json`.
    motion_recipes: HashMap<MotionRecipe, Vec<String>>,
    /// Scene-space lettering boxes from `cluster-motion.json`.
    pub motion_fields: HashMap<String, TextField>,
    /// Validated moving RPM and speed strips from `cluster-motion.json`.
    pub motion_strips: MotionStrips,
    /// Validated timing tables from `cluster-motion.json`.
    pub motion_timing: Timing,
    /// Solid brick shades read from `brick-0` through `brick-7` in `cluster-motion.json`.
    pub brick_colors: [Color32; BRICK_COLORS],
    /// Cruise-control and speed-limiter recipes and set-speed numerals from `cluster-regulation.json`.
    pub regulation: RegulationArt,
}

/// A step of the drawing.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Layer(String),
    /// The control's current pose (an index into `Artwork::controls`).
    Control(usize),
}

/// Shapes in paint order.
pub type Layer = Vec<Shape>;

/// A path and how it is painted: filled first, then stroked.
#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    pub path: Path,
    pub rule: FillRule,
    pub fill: Option<Paint>,
    pub stroke: Option<Stroke>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stroke {
    pub paint: Paint,
    pub width: f32,
    pub cap: Cap,
    pub join: Join,
    pub dash: Option<Vec<f32>>,
}

/// A colour, not premultiplied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub rgb: [u8; 3],
    pub alpha: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Paint {
    Solid(Color),
    Gradient(Gradient),
}

/// A gradient in its own coordinates, which `transform` maps into the scene's. Outside its
/// stops it keeps the end colours; between them it blends in sRGB.
#[derive(Clone, Debug, PartialEq)]
pub struct Gradient {
    pub shape: GradientShape,
    pub stops: Vec<(f32, Color)>,
    pub transform: Affine,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GradientShape {
    Linear { from: Pos2, to: Pos2 },
    Radial { center: Pos2, radius: f32 },
}

/// A control whose look changes: a layer per state, plus an optional rotating cap symbol drawn
/// over the pose body.
#[derive(Clone, Debug)]
pub struct Control {
    pub id: String,
    pub kind: ControlKind,
    /// Where it takes the pointer.
    pub area: Area,
    /// The layer of each pose: all poses of its kind, checked when loading.
    states: HashMap<Pose, String>,
    /// Standalone rotating cap symbol split off this control's poses at load time (dashboard
    /// volume knob's power symbol).
    pub rotating_cap: Option<RotatingCap>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ControlKind {
    Button,
    /// Two-position control with a rest pose plus a first and second pressed pose (either a
    /// steering-wheel rocker split horizontally, or two separate outlines sharing one overlay).
    TwoWay,
    /// A scroll wheel: turns, and can be pushed.
    Roller,
    /// A rotary knob: turns, and can be pushed.
    Knob,
}

impl ControlKind {
    /// The poses a control of the kind has.
    pub fn poses(self) -> Vec<Pose> {
        match self {
            ControlKind::Button => vec![Pose::Rest, Pose::Pressed],
            ControlKind::TwoWay => vec![Pose::Rest, Pose::First, Pose::Second],
            ControlKind::Roller | ControlKind::Knob => (0..PHASES)
                .flat_map(|phase| [false, true].map(|pushed| Pose::Turned { pushed, phase }))
                .collect(),
        }
    }
}

/// The part of the scene a control takes the pointer in.
#[derive(Clone, Debug, PartialEq)]
pub enum Area {
    Ellipse {
        center: Pos2,
        radii: Vec2,
    },
    Outline(Outline),
    /// One outline split horizontally at `split_y` (`p.y < split_y` is the first end).
    SplitOutline {
        outline: Outline,
        split_y: f32,
    },
    /// Two separate closed hit outlines sharing one drawn overlay (first, second).
    Pair(Outline, Outline),
}

impl Area {
    /// Whether `p` is inside, or no farther than `tolerance` outside an outline.
    pub fn contains(&self, p: Pos2, tolerance: f32) -> bool {
        match self {
            Area::Ellipse { center, radii } => ((p - *center) / *radii).length_sq() <= 1.0,
            Area::Outline(outline) | Area::SplitOutline { outline, .. } => {
                outline.contains(p, tolerance)
            }
            Area::Pair(first, second) => {
                first.contains(p, tolerance) || second.contains(p, tolerance)
            }
        }
    }
}

/// Which end or button of a two-way control a point hits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    First,
    Second,
}

/// How a control looks: the artwork's states.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pose {
    Rest,
    Pressed,
    /// First end or button of a two-way control (`plus` on a rocker, `lock` on the key fob).
    First,
    /// Second end or button of a two-way control (`minus` on a rocker, `unlock` on the key fob).
    Second,
    /// A roller or knob, released or pushed, in one of the phases of its grip's ridges.
    Turned {
        pushed: bool,
        phase: u8,
    },
}

/// How far outside a roller's outline the pointer still takes it, in scene units: rollers are
/// narrow.
const ROLLER_TOLERANCE: f32 = 3.5;
/// The share of a knob's radius that is its cap, which pushes it; the rim outside turns it.
const KNOB_CAP: f32 = 0.69;

/// The phases of a roller's or knob's ridges: one step of the grip's pattern.
pub const PHASES: u8 = 8;

impl Pose {
    /// A roller or knob turned to `position` steps from where it started: its ridges advance one
    /// phase per step, round and round.
    pub fn turned(pushed: bool, position: i32) -> Pose {
        Pose::Turned { pushed, phase: position.rem_euclid(i32::from(PHASES)) as u8 }
    }

    /// The pose the artwork names `state`: `rest`, `pressed`, `plus`, `minus`, or `free-<phase>`
    /// and `push-<phase>`.
    fn parse(state: &str) -> Option<Pose> {
        Some(match state {
            "rest" => Pose::Rest,
            "pressed" => Pose::Pressed,
            "plus" => Pose::First,
            "minus" => Pose::Second,
            _ => {
                let (grip, phase) = state.split_once('-')?;
                let pushed = match grip {
                    "free" => false,
                    "push" => true,
                    _ => return None,
                };
                let phase = phase.parse().ok().filter(|&phase| phase < PHASES)?;
                Pose::Turned { pushed, phase }
            }
        })
    }
}

impl Control {
    /// The layer that draws the control in `pose`, one of its kind's poses.
    pub fn layer(&self, pose: Pose) -> &str {
        &self.states[&pose]
    }

    /// Whether the control takes the pointer at `p`.
    pub fn contains(&self, p: Pos2) -> bool {
        self.area.contains(p, 0.0)
    }

    /// Whether the pointer at `p` is on the control or, for a narrow roller, just beside it.
    pub fn is_near(&self, p: Pos2) -> bool {
        let tolerance = if self.kind == ControlKind::Roller { ROLLER_TOLERANCE } else { 0.0 };
        self.area.contains(p, tolerance)
    }

    /// Which end or button of a two-way control `p` hits (`p.y < split_y` on a split rocker
    /// outline, or the matching outline of a two-button pair); `None` outside both or on other
    /// control kinds.
    pub fn two_way_end(&self, p: Pos2) -> Option<End> {
        match &self.area {
            Area::SplitOutline { outline, split_y } if outline.contains(p, 0.0) => {
                Some(if p.y < *split_y { End::First } else { End::Second })
            }
            Area::Pair(first, second) => {
                if first.contains(p, 0.0) {
                    Some(End::First)
                } else if second.contains(p, 0.0) {
                    Some(End::Second)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Whether `p` is on a knob's cap, which pushes it, rather than on its rim.
    pub fn is_cap(&self, p: Pos2) -> bool {
        self.kind == ControlKind::Knob
            && matches!(&self.area, Area::Ellipse { center, radii }
                if ((p - *center) / *radii).length() <= KNOB_CAP)
    }
}

impl Artwork {
    pub fn layer(&self, id: &str) -> &[Shape] {
        self.layers.get(id).map_or(&[], Vec::as_slice)
    }

    /// One slot-local layer from `personal-widgets.json`.
    pub fn personal_layer(&self, id: &str) -> &[Shape] {
        self.personal_layers.get(id).map_or(&[], Vec::as_slice)
    }

    /// Ordered scene-space layer IDs for one named recipe in `cluster-motion.json`.
    pub fn recipe(&self, recipe: MotionRecipe) -> &[String] {
        self.motion_recipes.get(&recipe).map_or(&[], Vec::as_slice)
    }

    /// The whole drawing, back to front: the scene, and the roof panel over it where the car
    /// has a telematics box (`roof_panel`).
    pub fn drawing(&self, roof_panel: bool) -> impl DoubleEndedIterator<Item = &Item> {
        let overhead: &[Item] = if roof_panel { &self.overhead } else { &[] };
        self.order.iter().chain(overhead)
    }

    /// The scene's hit box of a control without poses (e.g. a panel key).
    pub fn hit_box(&self, id: &str) -> Option<Rect> {
        self.boxes.get(id).copied()
    }

    /// The bounds of a layer's paths, strokes included.
    pub fn layer_bounds(&self, id: &str) -> Rect {
        self.layer(id).iter().fold(Rect::NOTHING, |bounds, shape| bounds.union(shape.bounds()))
    }
}

impl Paint {
    /// The paint at `opacity` of its strength.
    fn faded(mut self, opacity: f32) -> Paint {
        match &mut self {
            Paint::Solid(color) => color.alpha *= opacity,
            Paint::Gradient(gradient) => {
                gradient.stops.iter_mut().for_each(|(_, color)| color.alpha *= opacity);
            }
        }
        self
    }

    fn transformed(&self, m: &Affine) -> Paint {
        match self {
            Paint::Solid(color) => Paint::Solid(*color),
            Paint::Gradient(gradient) => Paint::Gradient(Gradient {
                shape: gradient.shape,
                stops: gradient.stops.clone(),
                transform: gradient.transform.then(m),
            }),
        }
    }
}

impl Stroke {
    fn transformed(&self, m: &Affine) -> Stroke {
        let scale = m.length_scale();
        Stroke {
            paint: self.paint.transformed(m),
            width: self.width * scale,
            cap: self.cap,
            join: self.join,
            dash: self.dash.as_ref().map(|dash| dash.iter().map(|d| d * scale).collect()),
        }
    }
}

impl Shape {
    /// This shape mapped through `m`, updating its path, any gradient transforms, and stroke
    /// widths/dashes.
    pub fn transformed(&self, m: &Affine) -> Shape {
        Shape {
            path: self.path.transformed(m),
            rule: self.rule,
            fill: self.fill.as_ref().map(|p| p.transformed(m)),
            stroke: self.stroke.as_ref().map(|s| s.transformed(m)),
        }
    }

    /// A box the shape's pixels are sure to lie in: its path's bounds, grown by the stroke
    /// (twice its width, for miter joins).
    pub fn bounds(&self) -> Rect {
        let grow = self.stroke.as_ref().map_or(0.0, |s| s.width * 2.0);
        self.path.bounds().expand(grow)
    }
}

#[cfg(test)]
mod tests {
    use eframe::egui::vec2;

    use super::format::{GradientDef, ShapeDef};
    use super::load::{
        BACKGROUND, CLUSTER_MOTION, CLUSTER_REGULATION, EMBEDDED, Files, HEAD_UNIT, KEY_FOB,
        OVERHEAD, PERSONAL, PRE_START, SCENE, color, parse, shape, states,
    };
    use super::*;

    fn control(id: &str) -> &'static Control {
        artwork().controls.iter().find(|c| c.id == id).unwrap()
    }

    #[test]
    fn the_laptop_split_must_leave_a_screen_and_a_deck() {
        for index in [0, 17] {
            let lid = EMBEDDED.lid.replace(r#""deckStart":9"#, &format!(r#""deckStart":{index}"#));
            assert!(parse(Files { lid: &lid, ..EMBEDDED }).is_err());
        }
    }

    #[test]
    fn a_missing_selector_pose_or_occluding_layer_fails_at_startup() {
        for invalid in [
            EMBEDDED.lever.replace(r#""pivot""#, r#""extra":1,"pivot""#),
            EMBEDDED.lever.replace(r#""M":{"degrees""#, r#""X":{"degrees""#),
            EMBEDDED.lever.replace("steering-wheel", "unknown-wheel"),
        ] {
            assert!(parse(Files { lever: &invalid, ..EMBEDDED }).is_err());
        }
    }

    #[test]
    fn a_shifted_personal_backdrop_fails_at_startup() {
        let shifted = BACKGROUND.replace("[1700,132,800,480]", "[1701,132,800,480]");
        assert!(parse(Files { background: &shifted, ..EMBEDDED }).is_err());
    }

    #[test]
    fn a_zero_tachometer_limit_fails_at_startup() {
        let stopped = PERSONAL.replace(r#""max":7000"#, r#""max":0"#);
        assert!(parse(Files { personal: &stopped, ..EMBEDDED }).is_err());
    }

    #[test]
    fn a_zero_height_temperature_bar_fails_at_startup() {
        let flat = PERSONAL.replace(r#""top":262"#, r#""top":454"#);
        assert!(parse(Files { personal: &flat, ..EMBEDDED }).is_err());
    }

    #[test]
    fn missing_personal_readings_and_translated_fields_fail_at_startup() {
        for id in ["trip-range", "temp-heading"] {
            let mut art = parse(EMBEDDED).unwrap();
            art.widget_fields.remove(id);
            let error = crate::dashboard::motion::check(&art).unwrap_err();
            assert!(error.contains(id));
        }
    }

    #[test]
    fn the_embedded_artwork_loads() {
        let art = artwork();
        assert_eq!(art.size, vec2(2688.0, 1512.0));
        assert_eq!(art.touchscreen, Rect::from_min_size(pos2(1416.0, 924.0), vec2(800.0, 480.0)));
        assert_eq!(art.navigation.min, pos2(1700.0, 132.0));
        assert_eq!(art.console, Rect::from_min_size(pos2(38.0, 846.0), vec2(896.0, 560.0)));
        assert!(art.hit_box("hu-nav").is_some());
        // The steering wheel's 14 controls, START/STOP and the volume knob, the smart key fob,
        // and the roof panel's two buttons.
        assert_eq!(art.controls.len(), 19);
        assert_eq!(art.overhead.len(), 3);
        assert!(!art.order.iter().any(|item| art.overhead.contains(item)));
        assert!(!art.order.contains(&Item::Layer(STEERING_WHEEL.into())));
        let fob = art.controls.iter().find(|c| c.id == "key-fob").expect("key-fob control");
        assert_eq!(fob.kind, ControlKind::TwoWay);
        assert_eq!(fob.two_way_end(pos2(1090.0467, 1316.9947)), Some(End::First));
        assert_eq!(fob.two_way_end(pos2(1136.7867, 1398.1747)), Some(End::Second));
        assert_eq!(fob.two_way_end(pos2(1113.0, 1358.0)), None, "boot button is visual only");
        assert_eq!(
            fob.two_way_end(pos2(1156.0, 1456.0)),
            None,
            "mechanical release is visual only"
        );
        assert_eq!(art.pre_start.len(), 11);
        for id in &art.pre_start {
            assert!(!art.layer(id).is_empty(), "pre-start layer {id} is empty");
        }
        assert_eq!(art.welcome_order.len(), 10);
        for id in &art.welcome_order {
            assert!(!art.layer(id).is_empty(), "welcome layer {id} is empty");
        }
        // Personal and full-pane motion share five `assist-*` IDs in distinct namespaces.
        for id in ["assist-band-1", "assist-band-2", "assist-band-3", "assist-car", "assist-edges"]
        {
            assert!(!art.layer(id).is_empty(), "scene-space motion layer {id} missing");
            assert!(!art.personal_layer(id).is_empty(), "personal layer {id} missing");
            assert_ne!(art.layer(id), art.personal_layer(id), "{id} must stay distinct");
        }
        assert_eq!(MotionRecipe::ALL.len(), 12);
        assert_eq!(art.motion_strips.rpm.offset_y(0.0), -80.0);
        assert!((art.motion_strips.rpm.offset_y(2500.0) - 155.0).abs() < 1e-4);
        assert!((art.motion_strips.rpm.offset_y(5000.0) - 390.0).abs() < 1e-4);
        assert_eq!(art.motion_strips.rpm.offset_y(9000.0), art.motion_strips.rpm.offset_y(5000.0));
        assert_eq!(art.motion_strips.kmh.offset_y(0.0), 0.0);
        assert!((art.motion_strips.kmh.offset_y(90.0) - 445.5).abs() < 1e-4);
        assert!((art.motion_strips.kmh.offset_y(210.0) - 1039.5).abs() < 1e-4);
        assert_eq!(art.motion_strips.kmh.offset_y(300.0), art.motion_strips.kmh.offset_y(210.0));
        assert!(art.motion_fields.contains_key("speed-value"));
        assert!(art.pre_start_fields.contains_key("message"));
        assert!(art.layer_bounds("pre-parking-brake").is_positive());
        assert!(art.layer_bounds("pre-trip-unit").is_positive());
        assert!(art.layer_bounds("pre-odometer-unit").is_positive());
        assert_eq!(art.brick_colors[0], Color32::from_rgb(0x0a, 0x14, 0x2d));
        assert_eq!(art.brick_colors[7], Color32::from_rgb(0x36, 0x54, 0x7e));
        assert_eq!(art.motion_timing.pane, art.navigation);
        assert_eq!(art.motion_timing.body, art.layer_bounds("dark-left").union(art.navigation));
        let pre_header = art.layer("pre-background")[1..3]
            .iter()
            .fold(Rect::NOTHING, |b, s| b.union(s.bounds()));
        assert_eq!(art.motion_timing.header, pre_header);
        assert_eq!(art.regulation.speed_range(), (30, 180));
        assert_eq!(art.regulation.tints.active, [0x75, 0xff, 0x90]);
        assert_eq!(art.regulation.tints.paused, [0xa2, 0xb3, 0xc9]);
        assert!(art.layer("unset").is_empty(), "regulation layers stay scoped to RegulationArt");
        for recipe in RegulationRecipe::ALL {
            assert!(!art.regulation.recipe(recipe).is_empty(), "{recipe:?} empty");
        }
        for kmh in 30..=180 {
            assert!(!art.regulation.speed_layer(kmh).is_empty(), "set-{kmh} empty");
        }
        assert!(art.regulation.speed_layer(29).is_empty());
        assert!(art.regulation.speed_layer(181).is_empty());
    }

    #[test]
    fn malformed_pre_start_and_motion_artwork_are_rejected() {
        let wrong_vb = PRE_START.replace("[0.0,0.0,2688.0,1512.0]", "[0.0,0.0,1000.0,500.0]");
        assert!(parse(Files { pre_start: &wrong_vb, ..EMBEDDED }).is_err());

        let unknown_layer = PRE_START.replace("\"pre-parking-brake\",", "\"pre-nonexistent\",");
        assert!(parse(Files { pre_start: &unknown_layer, ..EMBEDDED }).is_err());

        let unknown_welcome = PRE_START.replace("\"pre-welcome-chrome\",", "\"pre-missing\",");
        assert_ne!(unknown_welcome, PRE_START);
        assert!(parse(Files { pre_start: &unknown_welcome, ..EMBEDDED }).is_err());

        let bad_local_vb = PRE_START.replace("[0,0,2000,760]", "[0,0,0,760]");
        assert_ne!(bad_local_vb, PRE_START);
        assert!(parse(Files { pre_start: &bad_local_vb, ..EMBEDDED }).is_err());

        let unknown_recipe = CLUSTER_MOTION.replace("\"fuel-fill\",", "\"fuel-missing\",");
        assert_ne!(unknown_recipe, CLUSTER_MOTION);
        assert!(parse(Files { cluster_motion: &unknown_recipe, ..EMBEDDED }).is_err());

        let empty_recipe = CLUSTER_MOTION.replace(
            "\"service\":[\"service\",\"service-oil\",\"service-distance\",\"service-weeks\"]",
            "\"service\":[]",
        );
        assert_ne!(empty_recipe, CLUSTER_MOTION);
        assert!(parse(Files { cluster_motion: &empty_recipe, ..EMBEDDED }).is_err());

        let bad_field_color = CLUSTER_MOTION.replace("\"#ffffff\"", "\"#zzzzzz\"");
        assert_ne!(bad_field_color, CLUSTER_MOTION);
        assert!(parse(Files { cluster_motion: &bad_field_color, ..EMBEDDED }).is_err());

        let wrong_motion_vb =
            CLUSTER_MOTION.replace("[0.0,0.0,2688.0,1512.0]", "[0.0,0.0,1000.0,500.0]");
        assert_ne!(wrong_motion_vb, CLUSTER_MOTION);
        assert!(parse(Files { cluster_motion: &wrong_motion_vb, ..EMBEDDED }).is_err());

        let missing_brick = CLUSTER_MOTION.replace("\"brick-7\"", "\"brick-99\"");
        assert_ne!(missing_brick, CLUSTER_MOTION);
        assert!(parse(Files { cluster_motion: &missing_brick, ..EMBEDDED }).is_err());

        let missing_layer = CLUSTER_MOTION.replace("\"pane-night\"", "\"pane-missing\"");
        assert_ne!(missing_layer, CLUSTER_MOTION);
        let parsed = parse(Files { cluster_motion: &missing_layer, ..EMBEDDED })
            .expect("art parses without motion::compose coupling");
        assert!(crate::dashboard::motion::check(&parsed).is_err());

        let wrong_fob_vb = KEY_FOB.replace("2688", "1000");
        assert_ne!(wrong_fob_vb, KEY_FOB);
        assert!(parse(Files { key_fob: &wrong_fob_vb, ..EMBEDDED }).is_err());
        let missing_unlock = KEY_FOB.replace("\"unlock\":{", "\"other\":{");
        assert_ne!(missing_unlock, KEY_FOB);
        assert!(parse(Files { key_fob: &missing_unlock, ..EMBEDDED }).is_err());
        let extra_draw_order = KEY_FOB.replace("\"drawOrder\":[\"idle\"]", "\"drawOrder\":[]");
        assert_ne!(extra_draw_order, KEY_FOB);
        assert!(parse(Files { key_fob: &extra_draw_order, ..EMBEDDED }).is_err());
        let wrong_overhead_vb =
            OVERHEAD.replace("[0.0,0.0,2688.0,1512.0]", "[0.0,0.0,1000.0,500.0]");
        assert_ne!(wrong_overhead_vb, OVERHEAD);
        assert!(parse(Files { overhead: &wrong_overhead_vb, ..EMBEDDED }).is_err());
        let missing_indicator = OVERHEAD.replace("\"indicator\":", "\"other\":");
        assert_ne!(missing_indicator, OVERHEAD);
        assert!(parse(Files { overhead: &missing_indicator, ..EMBEDDED }).is_err());
        let missing_light_layer = OVERHEAD.replace(
            "\"pressed\":\"oh-indicator-pressed\"",
            "\"pressed\":\"oh-indicator-missing\"",
        );
        assert_ne!(missing_light_layer, OVERHEAD);
        assert!(parse(Files { overhead: &missing_light_layer, ..EMBEDDED }).is_err());
        let extra_light_pose = OVERHEAD.replace(
            "\"pressed\":\"oh-indicator-pressed\"}",
            "\"pressed\":\"oh-indicator-pressed\",\"blink\":\"oh-indicator-rest\"}",
        );
        assert_ne!(extra_light_pose, OVERHEAD);
        assert!(parse(Files { overhead: &extra_light_pose, ..EMBEDDED }).is_err());
        let mut empty_light_value: serde_json::Value = serde_json::from_str(OVERHEAD).unwrap();
        empty_light_value["layers"]["oh-sos-lit-rest"] = serde_json::json!([]);
        let empty_light = serde_json::to_string(&empty_light_value).unwrap();
        assert!(parse(Files { overhead: &empty_light, ..EMBEDDED }).is_err());

        let rocker_in_head_unit = HEAD_UNIT.replacen("\"button\"", "\"rocker\"", 1);
        assert_ne!(rocker_in_head_unit, HEAD_UNIT);
        assert!(parse(Files { head_unit: &rocker_in_head_unit, ..EMBEDDED }).is_err());

        let wrong_hu_vb = HEAD_UNIT.replace("[0.0,0.0,2688.0,1512.0]", "[0.0,0.0,1000.0,500.0]");
        assert_ne!(wrong_hu_vb, HEAD_UNIT);
        assert!(parse(Files { head_unit: &wrong_hu_vb, ..EMBEDDED }).is_err());

        let wrong_reg_vb =
            CLUSTER_REGULATION.replace("[0.0,0.0,2688.0,1512.0]", "[0.0,0.0,1000.0,500.0]");
        assert_ne!(wrong_reg_vb, CLUSTER_REGULATION);
        assert!(parse(Files { cluster_regulation: &wrong_reg_vb, ..EMBEDDED }).is_err());
        let wrong_replace = CLUSTER_REGULATION.replace("\"cl-cruise\"", "\"cl-speed-limit\"");
        assert_ne!(wrong_replace, CLUSTER_REGULATION);
        assert!(parse(Files { cluster_regulation: &wrong_replace, ..EMBEDDED }).is_err());
        let missing_speed = CLUSTER_REGULATION.replace("\"set-180\":", "\"set-181\":");
        assert_ne!(missing_speed, CLUSTER_REGULATION);
        assert!(parse(Files { cluster_regulation: &missing_speed, ..EMBEDDED }).is_err());
        let bad_tint = CLUSTER_REGULATION.replace("\"#75ff90\"", "\"#zzzzzz\"");
        assert_ne!(bad_tint, CLUSTER_REGULATION);
        assert!(parse(Files { cluster_regulation: &bad_tint, ..EMBEDDED }).is_err());
    }

    #[test]
    fn split_rotating_cap_rejects_every_malformed_power_rotation_invariant() {
        let parse_hu = |json: &str| parse(Files { head_unit: json, ..EMBEDDED });

        // Non-positive degreesPerPhase / wrapDegrees.
        for (deg, wrap) in [("0", "0"), ("-4.5", "-36")] {
            let bad = HEAD_UNIT
                .replace("\"degreesPerPhase\":4.5", &format!("\"degreesPerPhase\":{deg}"))
                .replace("\"wrapDegrees\":36", &format!("\"wrapDegrees\":{wrap}"));
            assert!(parse_hu(&bad).unwrap_err().contains("positive"), "{deg}/{wrap}");
        }

        // wrapDegrees != PHASES * degreesPerPhase.
        let bad_wrap = HEAD_UNIT.replace("\"wrapDegrees\":36", "\"wrapDegrees\":40");
        assert!(parse_hu(&bad_wrap).unwrap_err().contains("wrapDegrees"));

        // degreesPerPhase must divide 360° into [PHASES, 360] steps.
        for (deg, wrap, label) in [
            ("4.501", "36.008", "non-divisor"),
            ("60", "480", "fewer than PHASES steps"),
            ("0.5", "4", "more than 360 steps"),
        ] {
            let bad = HEAD_UNIT
                .replace("\"degreesPerPhase\":4.5", &format!("\"degreesPerPhase\":{deg}"))
                .replace("\"wrapDegrees\":36", &format!("\"wrapDegrees\":{wrap}"));
            assert!(parse_hu(&bad).unwrap_err().contains("divide 360°"), "{label}");
        }

        // pushPivot - pivot != bakedPushOffset.
        let bad_pivot = HEAD_UNIT.replace("2549.16667", "2550.0");
        assert!(parse_hu(&bad_pivot).unwrap_err().contains("bakedPushOffset"));

        // pathIndex != -1.
        let bad_index = HEAD_UNIT.replace("\"pathIndex\":-1", "\"pathIndex\":0");
        assert!(parse_hu(&bad_index).unwrap_err().contains("pathIndex"));

        // Missing pose layer referenced by the knob's states map.
        let mut missing_layer: serde_json::Value = serde_json::from_str(HEAD_UNIT).unwrap();
        missing_layer["layers"].as_object_mut().unwrap().remove("hu-volume-push-5");
        let missing_layer_json = serde_json::to_string(&missing_layer).unwrap();
        assert!(parse_hu(&missing_layer_json).unwrap_err().contains("missing volume pose layer"));

        // Pose layer without both knob body and trailing power symbol.
        let mut short_pose: serde_json::Value = serde_json::from_str(HEAD_UNIT).unwrap();
        let first = short_pose["layers"]["hu-volume-free-2"][0].clone();
        short_pose["layers"]["hu-volume-free-2"] = serde_json::json!([first]);
        let short_pose_json = serde_json::to_string(&short_pose).unwrap();
        assert!(parse_hu(&short_pose_json).unwrap_err().contains("knob body and trailing"));

        // Pushed power symbol geometry disagrees with pushPivot - pivot.
        let mut shifted_sym: serde_json::Value = serde_json::from_str(HEAD_UNIT).unwrap();
        let sym =
            shifted_sym["layers"]["hu-volume-push-2"].as_array_mut().unwrap().last_mut().unwrap();
        for cmd in sym["commands"].as_array_mut().unwrap() {
            let arr = cmd.as_array_mut().unwrap();
            for coord in arr.iter_mut().skip(1).step_by(2) {
                *coord = serde_json::json!(coord.as_f64().unwrap() + 10.0);
            }
        }
        let shifted_sym_json = serde_json::to_string(&shifted_sym).unwrap();
        assert!(parse_hu(&shifted_sym_json).unwrap_err().contains("disagrees"));

        // powerRotation present when no knob control exists in head-unit.json.
        let no_knob = HEAD_UNIT.replace("\"kind\":\"knob\"", "\"kind\":\"roller\"");
        assert!(parse_hu(&no_knob).unwrap_err().contains("exactly one knob control"));

        // Omitting powerRotation leaves the knob intact with no split cap (keyed on data, not id).
        let mut without_rot: serde_json::Value = serde_json::from_str(HEAD_UNIT).unwrap();
        without_rot.as_object_mut().unwrap().remove("powerRotation");
        let without_rot_json = serde_json::to_string(&without_rot).unwrap();
        let art = parse_hu(&without_rot_json).expect("head-unit without powerRotation parses");
        let knob = art.controls.iter().find(|c| c.id == "hu-volume").unwrap();
        assert!(knob.rotating_cap.is_none());
    }

    #[test]
    fn the_scene_names_the_head_unit_controls_and_smart_key_exactly_once() {
        for name in ["hu-start", "hu-volume", "key-fob"] {
            let item = format!("\"{name}\",");
            for replacement in [String::new(), item.repeat(2)] {
                let scene = SCENE.replace(&item, &replacement);
                assert!(parse(Files { scene: &scene, ..EMBEDDED }).is_err());
            }
        }
    }

    #[test]
    fn a_head_unit_control_cannot_replace_the_smart_key() {
        let conflicting = HEAD_UNIT.replace("\"id\":\"hu-volume\"", "\"id\":\"key-fob\"");
        let result = parse(Files { head_unit: &conflicting, ..EMBEDDED });
        assert!(result.err().unwrap().contains("reserved"));
    }

    #[test]
    fn every_control_has_every_pose_of_its_kind() {
        let art = artwork();
        let wheel = art
            .controls
            .iter()
            .filter(|c| matches!(c.area, Area::Outline(_) | Area::SplitOutline { .. }));
        let count = |controls: &mut dyn Iterator<Item = &Control>| {
            controls.map(|c| c.kind.poses().len()).sum::<usize>()
        };
        assert_eq!(count(&mut wheel.clone()), 86, "the steering wheel's 14 controls");
        assert_eq!(
            count(&mut art.controls.iter()),
            86 + 18 + 4 + 3,
            "and START/STOP, the knob, the roof panel's buttons, and the key fob"
        );
        for control in &art.controls {
            for pose in control.kind.poses() {
                assert!(!art.layer(control.layer(pose)).is_empty(), "{} {pose:?}", control.id);
            }
        }
    }

    #[test]
    fn states_must_be_the_poses_of_the_kind() {
        let named = |names: &[&str]| -> HashMap<String, String> {
            names.iter().map(|n| (n.to_string(), format!("layer-{n}"))).collect()
        };
        let button = states("b", ControlKind::Button, &named(&["rest", "pressed"])).unwrap();
        assert_eq!(button[&Pose::Pressed], "layer-pressed");
        assert!(states("b", ControlKind::Button, &named(&["rest"])).is_err(), "missing");
        let extra = named(&["rest", "pressed", "plus"]);
        assert!(states("b", ControlKind::Button, &extra).is_err(), "not a button's");
        let knob = (0..PHASES).flat_map(|k| [format!("free-{k}"), format!("push-{k}")]);
        let knob: Vec<String> = knob.collect();
        let names: Vec<&str> = knob.iter().map(String::as_str).collect();
        let parsed = states("k", ControlKind::Knob, &named(&names)).unwrap();
        assert_eq!(parsed[&Pose::turned(true, 11)], "layer-push-3");
        assert!(
            states("k", ControlKind::Knob, &named(&[&names[..], &["free-8"]].concat())).is_err()
        );
    }

    #[test]
    fn the_wheel_is_placed_in_the_scene() {
        let pause = control("pause");
        // The pause key's centre on the wheel, through the scene's wheel matrix.
        assert!(pause.area.contains(pos2(354.0 * 0.98 - 40.0, 498.0 * 0.98 - 61.76), 0.0));
        let speed = control("speed");
        let Area::SplitOutline { split_y, .. } = speed.area else { panic!("{:?}", speed.area) };
        assert!((split_y - (558.0 * 0.98 - 61.76)).abs() < 1e-3);
        let knob = control("hu-volume");
        assert!(knob.area.contains(pos2(2555.0, 999.0), 0.0));
        assert!(!knob.area.contains(pos2(2555.0 + 90.0, 999.0), 0.0));
    }

    #[test]
    fn the_roof_panel_sits_above_the_cluster_clear_of_the_scenes_controls() {
        let art = artwork();
        let panel = art.layer_bounds("oh-panel");
        let cluster = art.navigation.union(art.layer_bounds("cl-header-art"));
        assert!(panel.max.y <= cluster.min.y + 1.0, "{panel:?} over the cluster {cluster:?}");
        assert!(panel.min.x >= cluster.min.x && panel.max.x <= cluster.max.x);
        let assistance = control("oh-assistance");
        let sos = control("oh-sos");
        let (Area::Ellipse { center: assist_c, .. }, Area::Ellipse { center: sos_c, .. }) =
            (&assistance.area, &sos.area)
        else {
            panic!("expected elliptical overhead button areas");
        };
        assert_eq!(*assist_c, pos2(1772.0, 35.0), "Assistance is on the left");
        assert_eq!(*sos_c, pos2(1878.0, 35.0), "SOS is on the right");
        assert!(assist_c.x < sos_c.x);
        for button in [assistance, sos] {
            assert_eq!(button.kind, ControlKind::Button);
            let Area::Ellipse { center, .. } = button.area else { panic!("{}", button.id) };
            assert!(panel.contains(center), "{} on the panel", button.id);
            assert!(button.contains(center) && !button.contains(center + vec2(30.0, 0.0)));
            for pose in [Pose::Rest, Pose::Pressed] {
                assert!(panel.contains_rect(art.layer_bounds(button.layer(pose)).shrink(1.0)));
            }
        }
        let lights = &art.overhead_lights;
        assert_eq!(lights.assistance.layer(false), "oh-assistance-lit-rest");
        assert_eq!(lights.assistance.layer(true), "oh-assistance-lit-pressed");
        assert_eq!(lights.sos.layer(false), "oh-sos-lit-rest");
        assert_eq!(lights.sos.layer(true), "oh-sos-lit-pressed");
        assert_eq!(lights.indicator.layer(false), "oh-indicator-rest");
        assert_eq!(lights.indicator.layer(true), "oh-indicator-pressed");
        for id in lights.layer_ids() {
            assert!(!art.layer(id).is_empty(), "light layer {id} is empty");
            assert!(
                panel.contains_rect(art.layer_bounds(id).shrink(1.0)),
                "light layer {id} lies inside the roof panel"
            );
        }
    }

    #[test]
    fn poses_are_read_from_the_artworks_names() {
        assert_eq!(Pose::parse("rest"), Some(Pose::Rest));
        assert_eq!(Pose::parse("minus"), Some(Pose::Second));
        assert_eq!(Pose::parse("free-3"), Some(Pose::turned(false, 3)));
        assert_eq!(Pose::parse("push-1"), Some(Pose::turned(true, 9)));
        assert_eq!(Pose::turned(false, -1), Pose::Turned { pushed: false, phase: 7 }, "backwards");
        for bad in ["free-8", "spin-1", "free-", "push-x", ""] {
            assert_eq!(Pose::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn head_unit_states_match_the_revised_press_and_rotation_spec() {
        let art = artwork();
        // Only the volume knob carries a rotating cap symbol split off its 16 pose bodies.
        for ctrl in &art.controls {
            assert_eq!(ctrl.rotating_cap.is_some(), ctrl.id == "hu-volume", "{}", ctrl.id);
        }
        let volume = control("hu-volume");
        let cap = volume.rotating_cap.as_ref().expect("hu-volume rotating cap");
        assert!((cap.pivot().x - 2555.1667).abs() < 1e-4 && (cap.pivot().y - 999.0).abs() < 1e-4);
        assert!(
            (cap.push_pivot().x - 2549.1667).abs() < 1e-4
                && (cap.push_pivot().y - 998.0).abs() < 1e-4
        );
        assert_eq!(cap.push_offset(), vec2(-6.0, -1.0));
        assert_eq!(cap.steps_per_turn(), 80);
        assert_eq!(cap.offset(false), Vec2::ZERO);
        assert_eq!(cap.offset(true), vec2(-6.0, -1.0));
        assert_eq!(cap.step_index(0), 0);
        assert_eq!(cap.step_index(80), 0);
        assert_eq!(cap.step_index(-80), 0);
        assert_eq!(cap.step_index(-1), 79);
        assert_eq!(cap.step_index(40), 40);

        // Positive rotary steps turn clockwise on screen (+Y down), matching the direction the
        // knob body's top grip ridges travel from phase 0 -> phase 1; negative steps turn CCW.
        let ridge_x = |layer: &str| match art.layer(layer)[2].path.segments[0] {
            geometry::Segment::MoveTo(p) => p.x,
            other => panic!("expected MoveTo on grip ridge, got {other:?}"),
        };
        assert!(
            ridge_x("hu-volume-free-1") > ridge_x("hu-volume-free-0"),
            "top grip ridge moves right (+X = clockwise) from phase 0 to phase 1"
        );
        let stem_tip = |shape: &Shape| {
            // Segment 5 is the MoveTo at the 12 o'clock top of the power symbol's vertical bar.
            match shape.path.segments[5] {
                geometry::Segment::MoveTo(p) => p,
                other => panic!("expected MoveTo for power stem tip, got {other:?}"),
            }
        };
        let tip0 = stem_tip(&cap.symbol_at(0));
        assert!(
            (tip0.x - cap.pivot().x).abs() < 1e-3 && tip0.y < cap.pivot().y - 10.0,
            "phase-0 stem starts at 12 o'clock above pivot: {tip0:?}"
        );
        let tip_cw1 = stem_tip(&cap.symbol_at(cap.step_index(1)));
        let tip_ccw1 = stem_tip(&cap.symbol_at(cap.step_index(-1)));
        assert!(
            tip_cw1.x > tip0.x + 0.9 && tip_cw1.y > tip0.y,
            "+1 step moves 12 o'clock tip right (+X = CW): tip0={tip0:?}, tip_cw1={tip_cw1:?}"
        );
        assert!(
            tip_ccw1.x < tip0.x - 0.9 && tip_ccw1.y > tip0.y,
            "-1 step moves 12 o'clock tip left (-X = CCW): tip0={tip0:?}, tip_ccw1={tip_ccw1:?}"
        );
        // Quarter-turn (+20 steps = 90° CW -> 3 o'clock; -20 steps = 90° CCW -> 9 o'clock).
        let r = cap.pivot().y - tip0.y;
        let tip_cw90 = stem_tip(&cap.symbol_at(cap.step_index(20)));
        let tip_ccw90 = stem_tip(&cap.symbol_at(cap.step_index(-20)));
        assert!(
            tip_cw90.distance(pos2(cap.pivot().x + r, cap.pivot().y)) < 1e-2,
            "+20 steps must place stem at 3 o'clock: {tip_cw90:?}"
        );
        assert!(
            tip_ccw90.distance(pos2(cap.pivot().x - r, cap.pivot().y)) < 1e-2,
            "-20 steps must place stem at 9 o'clock: {tip_ccw90:?}"
        );

        // Rotating 180° (step 40) keeps the symbol centered on `pivot` when free and on
        // `push_pivot` once shifted by `offset(true)`, with zero double-translation.
        let sym0 = cap.symbol_at(0);
        let sym180 = cap.symbol_at(40);
        assert!(sym0.bounds().center().distance(cap.pivot()) < 2.0);
        assert!(sym180.bounds().center().distance(cap.pivot()) < 2.0);
        let pushed_center = sym180.bounds().center() + cap.offset(true);
        assert!(pushed_center.distance(cap.push_pivot()) < 2.0);

        // START/STOP pressed preserves the `hs-roll` radial gradient's stop opacities (transparent
        // center, soft contact shadow ring) and pre-scaled ~93% concentric lettering.
        let start_rest = art.layer("hu-start-rest");
        let start_pressed = art.layer("hu-start-pressed");
        let Some(Paint::Gradient(hs_roll)) = start_pressed.get(8).and_then(|s| s.fill.as_ref())
        else {
            panic!("hu-start-pressed shape 8 must carry the hs-roll radial gradient");
        };
        assert!(matches!(hs_roll.shape, GradientShape::Radial { .. }));
        let alphas: Vec<f32> = hs_roll.stops.iter().map(|(_, c)| c.alpha).collect();
        assert_eq!(alphas.len(), 11);
        assert_eq!(alphas[0], 0.0, "hs-roll center must stay transparent");
        assert_eq!(alphas[1], 0.0);
        assert!((alphas[2] - 0.05).abs() < 1e-4);
        assert!((alphas[5] - 0.58).abs() < 1e-4);
        assert_eq!(alphas[6], 1.0, "hs-roll contact shadow peak");
        assert!((alphas[10] - 0.72).abs() < 1e-4);

        let bounds_of =
            |shapes: &[Shape]| shapes.iter().fold(Rect::NOTHING, |b, s| b.union(s.path.bounds()));
        let rest_letters = bounds_of(&start_rest[8..]);
        let pressed_letters = bounds_of(&start_pressed[9..]);
        let ratio_x = pressed_letters.width() / rest_letters.width();
        let ratio_y = pressed_letters.height() / rest_letters.height();
        assert!(
            (ratio_x - 0.93).abs() < 0.01 && (ratio_y - 0.93).abs() < 0.01,
            "{ratio_x} {ratio_y}"
        );
        assert!(pressed_letters.center().distance(rest_letters.center()) < 1.0);
    }

    #[test]
    fn paints_resolve_with_their_opacity() {
        let gradients = HashMap::from([(
            "g".to_string(),
            serde_json::from_str::<GradientDef>(
                r##"{"type": "radial", "coords": [1, 2, 3], "stops": [[0, "#ff0000", 0.5]]}"##,
            )
            .unwrap(),
        )]);
        let def: ShapeDef = serde_json::from_str(
            r##"{"commands": [["M", 0, 0], ["L", 4, 0]], "opacity": 0.5, "width": 2,
                "fill": {"gradient": "g"}, "stroke": "#00ff80"}"##,
        )
        .unwrap();
        let double = Affine::from_array([2.0, 0.0, 0.0, 2.0, 0.0, 0.0]);
        let shape = shape(&def, &gradients, &double).unwrap();
        let Some(Paint::Gradient(fill)) = shape.fill else { panic!("{:?}", shape.fill) };
        assert_eq!(fill.stops, [(0.0, Color { rgb: [255, 0, 0], alpha: 0.25 })]);
        assert_eq!(fill.transform, double);
        let stroke = shape.stroke.unwrap();
        assert_eq!(stroke.paint, Paint::Solid(Color { rgb: [0, 255, 128], alpha: 0.5 }));
        assert_eq!(stroke.width, 4.0);
        assert_eq!(shape.path.bounds().max.x, 8.0);
        assert!(color("#12345", 1.0).is_err());
    }
}
