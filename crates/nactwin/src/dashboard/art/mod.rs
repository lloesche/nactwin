//! The cockpit's artwork (`assets/cockpit`), typed: layers of painted paths in one coordinate
//! system, the scene's 2688 × 1512 canvas, and the controls whose layers change with their
//! state.
//!
//! Ten files make it up. The scene draws the whole cockpit at rest. The head unit's poses
//! replace its START/STOP and volume-knob layers, the steering-wheel kit replaces its steering
//! wheel (a base drawing plus one pose per control, drawn in the wheel's own coordinates and
//! placed by the scene's wheel matrix), `pre-start.json` supplies the alternate pre-start upper
//! display in scene coordinates, `cluster-motion.json` supplies the upper-cluster animation parts
//! and measured timing tables, `cluster-regulation.json` supplies the cruise-control and
//! speed-limiter recipes replacing `cl-cruise`, `personal-widgets.json` supplies the two
//! configurable slots, `personal-background.json` supplies their shared backdrop, and
//! `key-fob.json` draws the smart key fob above the backup reader slot. The optional telematics
//! box adds a roof panel.
//! Loading maps the kit into scene coordinates, resolves every paint against its own file's
//! gradients and folds opacities into the paints, so what is left to draw is plain shapes.

mod format;
pub mod geometry;
mod regulation;
mod text;

use std::collections::HashMap;
use std::sync::LazyLock;

use eframe::egui::{Color32, Pos2, Rect, Vec2, pos2, vec2};

pub use self::format::{Cap, FillRule, Join, MotionRecipe, RegulationRecipe};
use self::format::{GradientDef, GradientKind, PaintDef, ShapeDef};
use self::geometry::{Affine, Outline, Path, Segment};
pub use self::regulation::RegulationArt;
use self::regulation::parse_regulation;
pub use self::text::TextField;
use self::text::{parse_pre_start_fields, parse_text_fields, validate_text_fields};
use crate::dashboard::motion::timing::{BRICK_COLORS, Timing};

const SCENE: &str = include_str!("../../../assets/cockpit/cockpit.json");
const HEAD_UNIT: &str = include_str!("../../../assets/cockpit/head-unit.json");
const WHEEL: &str = include_str!("../../../assets/cockpit/wheel.json");
const PRE_START: &str = include_str!("../../../assets/cockpit/pre-start.json");
const CLUSTER_MOTION: &str = include_str!("../../../assets/cockpit/cluster-motion.json");
const CLUSTER_REGULATION: &str = include_str!("../../../assets/cockpit/cluster-regulation.json");
const OVERHEAD: &str = include_str!("../../../assets/cockpit/overhead.json");
const KEY_FOB: &str = include_str!("../../../assets/cockpit/key-fob.json");

const PERSONAL: &str = include_str!("../../../assets/cockpit/personal-widgets.json");
const BACKGROUND: &str = include_str!("../../../assets/cockpit/personal-background.json");

/// Layer IDs in the order of the single cached Personal backdrop.
pub(super) const PERSONAL_BACKGROUND: [&str; 3] =
    ["personal-field", "personal-tint", "personal-hatch"];

struct Files<'a> {
    scene: &'a str,
    head_unit: &'a str,
    wheel: &'a str,
    pre_start: &'a str,
    cluster_motion: &'a str,
    cluster_regulation: &'a str,
    overhead: &'a str,
    key_fob: &'a str,
    personal: &'a str,
    background: &'a str,
}

const EMBEDDED: Files<'static> = Files {
    scene: SCENE,
    head_unit: HEAD_UNIT,
    wheel: WHEEL,
    pre_start: PRE_START,
    cluster_motion: CLUSTER_MOTION,
    cluster_regulation: CLUSTER_REGULATION,
    overhead: OVERHEAD,
    key_fob: KEY_FOB,
    personal: PERSONAL,
    background: BACKGROUND,
};

/// The scene layer the steering-wheel kit replaces.
const STEERING_WHEEL: &str = "steering-wheel";

/// The embedded artwork, read on first use.
pub fn artwork() -> &'static Artwork {
    static ARTWORK: LazyLock<Artwork> =
        LazyLock::new(|| Artwork::parse(EMBEDDED).expect("the embedded artwork is valid (tested)"));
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
        let (sin, cos) = degrees.to_radians().sin_cos();
        let [x, y] = self.rpm.pivot;
        Affine::from_array([cos, sin, -sin, cos, x - cos * x + sin * y, y - sin * x - cos * y])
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

/// The artwork, ready to draw.
#[derive(Debug)]
pub struct Artwork {
    /// The canvas, in scene units.
    pub size: Vec2,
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

/// A control whose look changes: a layer per state.
#[derive(Clone, Debug)]
pub struct Control {
    pub id: String,
    pub kind: ControlKind,
    /// Where it takes the pointer.
    pub area: Area,
    /// The layer of each pose: all poses of its kind, checked when loading.
    states: HashMap<Pose, String>,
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

    fn parse(files: Files<'_>) -> Result<Artwork, String> {
        let scene: format::SceneFile = read("cockpit.json", files.scene)?;
        let head_unit: format::PosesFile = read("head-unit.json", files.head_unit)?;
        let wheel: format::WheelFile = read("wheel.json", files.wheel)?;
        let pre_start: format::PreStartFile = read("pre-start.json", files.pre_start)?;
        let cluster_motion: format::MotionFile = read("cluster-motion.json", files.cluster_motion)?;
        let cluster_regulation: format::RegulationFile =
            read("cluster-regulation.json", files.cluster_regulation)?;
        let personal: format::PersonalFile = read("personal-widgets.json", files.personal)?;
        let background: format::PersonalBackground =
            read("personal-background.json", files.background)?;
        let overhead: format::OverheadFile = read("overhead.json", files.overhead)?;
        let key_fob: format::KeyFobFile = read("key-fob.json", files.key_fob)?;
        let navigation = screen(&scene.screens, "lvds-navigation")?;
        if personal.geometry.rpm.max <= 0.0 {
            return Err("personal-widgets.json: rpm.max must be positive".into());
        }
        let fills = &personal.geometry.fills;
        if fills.top >= fills.bottom {
            return Err("personal-widgets.json: fills.top must be less than fills.bottom".into());
        }
        for (file, phases) in [("head-unit.json", head_unit.phases), ("wheel.json", wheel.phases)] {
            if phases != PHASES {
                return Err(format!("{file}: {phases} phases, expected {PHASES}"));
            }
        }
        for (file, view_box) in [
            ("pre-start.json", pre_start.view_box),
            ("cluster-motion.json", cluster_motion.view_box),
            ("cluster-regulation.json", cluster_regulation.view_box),
            ("personal-widgets.json", personal.view_box),
            ("personal-background.json", background.view_box),
            ("overhead.json", overhead.view_box),
            ("key-fob.json", key_fob.view_box),
        ] {
            if view_box != scene.view_box {
                return Err(format!(
                    "{file}: viewBox {view_box:?} does not match cockpit.json {:?}",
                    scene.view_box
                ));
            }
        }

        let mut layers = HashMap::new();
        let in_scene = Affine::IDENTITY;
        let wheel_matrix = Affine::from_array(scene.wheel_matrix);
        for (file, defs, gradients, placement) in [
            ("cockpit.json", &scene.layers, &scene.gradients, &in_scene),
            ("head-unit.json", &head_unit.layers, &head_unit.gradients, &in_scene),
            ("wheel.json", &wheel.layers, &wheel.gradients, &wheel_matrix),
            ("pre-start.json", &pre_start.layers, &pre_start.gradients, &in_scene),
            ("cluster-motion.json", &cluster_motion.layers, &cluster_motion.gradients, &in_scene),
            ("personal-background.json", &background.layers, &background.gradients, &in_scene),
            ("overhead.json", &overhead.layers, &overhead.gradients, &in_scene),
            ("key-fob.json", &key_fob.layers, &key_fob.gradients, &in_scene),
        ] {
            insert_layers(file, defs, gradients, placement, &mut layers)?;
        }
        let personal_layers = parse_personal(&personal, &background, navigation, &mut layers)?;
        let regulation = parse_regulation(cluster_regulation)?;
        let scene_rect =
            Rect::from_min_size(Pos2::ZERO, vec2(scene.view_box[2], scene.view_box[3]));
        let pre_start_fields = parse_pre_start_fields(&pre_start, scene_rect)?;
        let motion_fields =
            parse_text_fields("cluster-motion.json", &cluster_motion.fields, &in_scene, None)?;
        let widget_fields =
            parse_text_fields("personal-widgets.json", &personal.fields, &in_scene, None)?
                .into_iter()
                .map(|(name, field)| {
                    let layer = field.layer.clone().ok_or_else(|| {
                        format!("personal-widgets.json: field {name} missing layer")
                    })?;
                    Ok((layer, field))
                })
                .collect::<Result<HashMap<_, _>, String>>()?;
        let brick_colors = extract_brick_colors(&layers)?;
        let left_bounds = layers
            .get("dark-left")
            .map(|shapes| shapes.iter().fold(Rect::NOTHING, |b, s| b.union(s.bounds())))
            .ok_or_else(|| "cluster-motion.json: missing dark-left".to_owned())?;
        let pre_bg = layers
            .get("pre-background")
            .ok_or_else(|| "pre-start.json: missing pre-background".to_owned())?;
        if pre_bg.len() < 3 {
            return Err(format!(
                "pre-start.json: pre-background needs at least 3 shapes, got {}",
                pre_bg.len()
            ));
        }
        let header_bounds = pre_bg[1..3].iter().fold(Rect::NOTHING, |b, s| b.union(s.bounds()));
        let motion_timing = cluster_motion.timing.with_bounds(left_bounds, header_bounds)?;

        let mut controls = Vec::new();
        let mut order = Vec::new();
        for id in ["hu-start", "key-fob"] {
            if scene.draw_order.iter().filter(|entry| *entry == id).count() != 1 {
                return Err(format!("cockpit.json: drawOrder must contain {id} once"));
            }
        }
        if head_unit.controls.iter().any(|control| control.id == "key-fob") {
            return Err("head-unit.json: key-fob is reserved for the smart key".into());
        }
        for id in scene.draw_order {
            if id == STEERING_WHEEL {
                order.push(Item::Layer(wheel.base.clone()));
                for def in &wheel.controls {
                    order.push(Item::Control(controls.len()));
                    controls.push(wheel_control(def, &wheel_matrix)?);
                }
            } else if id == "key-fob" {
                order.push(Item::Control(controls.len()));
                controls.push(key_fob_control(&key_fob.draw_order, &key_fob.controls)?);
            } else if let Some(def) = head_unit.controls.iter().find(|c| c.id == id) {
                order.push(Item::Control(controls.len()));
                controls.push(posed_control(def).map_err(|e| format!("head-unit.json: {e}"))?);
            } else {
                order.push(Item::Layer(id));
            }
        }
        let mut overhead_order = vec![Item::Layer(overhead.base)];
        for def in &overhead.controls {
            overhead_order.push(Item::Control(controls.len()));
            controls.push(posed_control(def).map_err(|e| format!("overhead.json: {e}"))?);
        }

        let artwork = Artwork {
            size: vec2(scene.view_box[2], scene.view_box[3]),
            layers,
            personal_layers,
            personal: personal.geometry,
            widgets: personal.widgets,
            widget_fields,
            order,
            pre_start: pre_start.draw_order,
            welcome_order: pre_start.welcome_order,
            pre_start_fields,
            overhead: overhead_order,
            overhead_lights: overhead.lights,
            controls,
            boxes: scene
                .controls
                .iter()
                .map(|(id, b)| {
                    let center = pos2(b.center[0], b.center[1]);
                    let size = vec2(b.half_size[0], b.half_size[1]) * 2.0;
                    (id.clone(), Rect::from_center_size(center, size))
                })
                .collect(),
            navigation,
            touchscreen: screen(&scene.screens, "lvds-touch")?,
            console: rect(scene.uart.rect),
            motion_recipes: cluster_motion.recipes,
            motion_fields,
            motion_timing,
            brick_colors,
            regulation,
        };
        artwork.check()?;
        Ok(artwork)
    }

    /// Every layer the drawing names exists, and every control's kind matches its hit area.
    fn check(&self) -> Result<(), String> {
        for control in &self.controls {
            let two_way_area = matches!(control.area, Area::SplitOutline { .. } | Area::Pair(..));
            if (control.kind == ControlKind::TwoWay) != two_way_area {
                return Err(format!(
                    "control {}: kind {:?} does not match area {:?}",
                    control.id, control.kind, control.area
                ));
            }
        }
        for id in self.overhead_lights.layer_ids() {
            if self.layers.get(id).is_none_or(Vec::is_empty) {
                return Err(format!("overhead.json: missing or empty light layer {id}"));
            }
        }
        let named = self.order.iter().chain(&self.overhead).filter_map(|item| match item {
            Item::Layer(id) => Some(id.as_str()),
            Item::Control(_) => None,
        });
        let pre_start = self.pre_start.iter().map(String::as_str);
        let posed = self.controls.iter().flat_map(|c| c.states.values().map(String::as_str));
        if let Some(id) =
            named.chain(pre_start).chain(posed).find(|id| !self.layers.contains_key(*id))
        {
            return Err(format!("no layer {id}"));
        }
        if self.welcome_order.is_empty() {
            return Err("pre-start.json: welcomeOrder must not be empty".into());
        }
        for id in &self.welcome_order {
            if self.layer(id).is_empty() {
                return Err(format!("pre-start.json: welcomeOrder layer {id} is missing or empty"));
            }
        }
        for recipe in MotionRecipe::ALL {
            let Some(ids) = self.motion_recipes.get(&recipe) else {
                return Err(format!("cluster-motion.json: missing recipe {recipe:?}"));
            };
            if ids.is_empty() {
                return Err(format!("cluster-motion.json: empty recipe {recipe:?}"));
            }
            for id in ids {
                if self.layer(id).is_empty() {
                    return Err(format!(
                        "cluster-motion.json: recipe {recipe:?} references missing or empty layer {id}"
                    ));
                }
            }
        }
        let scene_rect = Rect::from_min_size(Pos2::ZERO, self.size);
        validate_text_fields("cluster-motion.json", &self.motion_fields, scene_rect, &self.layers)?;
        validate_text_fields("pre-start.json", &self.pre_start_fields, scene_rect, &self.layers)?;
        Ok(())
    }
}

fn parse_personal(
    personal: &format::PersonalFile,
    background: &format::PersonalBackground,
    navigation: Rect,
    layers: &mut HashMap<String, Layer>,
) -> Result<HashMap<String, Layer>, String> {
    if rect(background.pane) != navigation {
        return Err("personal-background.json: pane does not match lvds-navigation".into());
    }
    if background.draw_order != PERSONAL_BACKGROUND {
        return Err("personal-background.json: unexpected layer order".into());
    }
    for id in PERSONAL_BACKGROUND {
        let Some(hex) = background.theme_fills.get(id) else {
            return Err(format!("personal-background.json: missing theme fill for {id}"));
        };
        let rgb = parse_hex_rgb(hex)?;
        let valid = layers.get(id).is_some_and(|paths| {
            !paths.is_empty()
                && paths.iter().all(|p| matches!(p.fill, Some(Paint::Solid(c)) if c.rgb == rgb))
        });
        if !valid {
            return Err(format!("personal-background.json: invalid solid layer {id}"));
        }
    }
    let mut personal_layers = HashMap::new();
    insert_layers(
        "personal-widgets.json",
        &personal.layers,
        &personal.gradients,
        &Affine::IDENTITY,
        &mut personal_layers,
    )?;
    // The Personal divider is composed on the full right pane outside both widget slots.
    let divider_shapes = personal_layers.remove(&personal.geometry.divider).ok_or_else(|| {
        format!("personal-widgets.json: missing divider layer {}", personal.geometry.divider)
    })?;
    if layers.insert(personal.geometry.divider.clone(), divider_shapes).is_some() {
        return Err(format!(
            "personal-widgets.json: layer {} is defined twice",
            personal.geometry.divider
        ));
    }
    let widgets = &personal.widgets;
    for id in [&widgets.trip, &widgets.temperature, &widgets.assistance, &widgets.rpm]
        .into_iter()
        .flatten()
    {
        if personal_layers.get(id).is_none_or(Vec::is_empty) {
            return Err(format!("personal-widgets.json: missing or empty layer {id}"));
        }
    }
    Ok(personal_layers)
}

fn insert_layers(
    file: &str,
    defs: &HashMap<String, Vec<ShapeDef>>,
    gradients: &HashMap<String, GradientDef>,
    placement: &Affine,
    target: &mut HashMap<String, Layer>,
) -> Result<(), String> {
    for (id, shapes) in defs {
        let shapes = shapes
            .iter()
            .map(|def| shape(def, gradients, placement))
            .collect::<Result<Layer, _>>()
            .map_err(|e| format!("{file}: layer {id}: {e}"))?;
        if target.insert(id.clone(), shapes).is_some() {
            return Err(format!("{file}: layer {id} is defined twice"));
        }
    }
    Ok(())
}

/// Reads the solid RGB fill colour of each `brick-0`..`brick-7` layer from `cluster-motion.json`.
fn extract_brick_colors(
    layers: &HashMap<String, Layer>,
) -> Result<[Color32; BRICK_COLORS], String> {
    let mut colors = [Color32::TRANSPARENT; BRICK_COLORS];
    for (i, slot) in colors.iter_mut().enumerate() {
        let name = format!("brick-{i}");
        let shape = layers
            .get(&name)
            .and_then(|shapes| shapes.first())
            .ok_or_else(|| format!("cluster-motion.json: missing {name}"))?;
        let Some(Paint::Solid(color)) = shape.fill else {
            return Err(format!("cluster-motion.json: {name} must have a solid fill colour"));
        };
        let [r, g, b] = color.rgb;
        *slot = Color32::from_rgb(r, g, b);
    }
    Ok(colors)
}

fn read<'a, T: serde::Deserialize<'a>>(file: &str, json: &'a str) -> Result<T, String> {
    serde_json::from_str(json).map_err(|e| format!("{file}: {e}"))
}

fn rect([x, y, w, h]: [f32; 4]) -> Rect {
    Rect::from_min_size(pos2(x, y), vec2(w, h))
}

fn screen(screens: &HashMap<String, [f32; 4]>, id: &str) -> Result<Rect, String> {
    screens.get(id).copied().map(rect).ok_or_else(|| format!("no screen {id}"))
}

fn kind(kind: format::Kind) -> ControlKind {
    match kind {
        format::Kind::Button => ControlKind::Button,
        format::Kind::Roller => ControlKind::Roller,
        format::Kind::Knob => ControlKind::Knob,
        format::Kind::Rocker => ControlKind::TwoWay,
    }
}

/// A control drawn in scene coordinates, with an elliptic hit area.
fn posed_control(def: &format::PoseControlDef) -> Result<Control, String> {
    if def.kind == format::Kind::Rocker {
        return Err(format!("control {}: an elliptic control cannot be a rocker", def.id));
    }
    let kind = kind(def.kind);
    Ok(Control {
        id: def.id.clone(),
        kind,
        area: Area::Ellipse {
            center: pos2(def.center[0], def.center[1]),
            radii: vec2(def.half_size[0], def.half_size[1]),
        },
        states: states(&def.id, kind, &def.states)?,
    })
}

/// The smart key fob overlay: one drawn control with two closed button outlines (`lock`, `unlock`).
fn key_fob_control(
    draw_order: &[String],
    controls: &HashMap<String, format::KeyFobControlDef>,
) -> Result<Control, String> {
    let [idle] = draw_order else {
        return Err(format!(
            "key-fob.json: expected one idle layer in drawOrder, got {draw_order:?}"
        ));
    };
    let button = |id: &str| -> Result<(&format::KeyFobControlDef, Outline), String> {
        let def =
            controls.get(id).ok_or_else(|| format!("key-fob.json: missing control {id:?}"))?;
        let outline = path(&def.outline).map_err(|e| format!("key-fob.json: control {id}: {e}"))?;
        Ok((def, Outline::new(&outline)))
    };
    let (lock, lock_outline) = button("lock")?;
    let (unlock, unlock_outline) = button("unlock")?;
    let states = HashMap::from([
        (Pose::Rest, idle.clone()),
        (Pose::First, lock.pressed.clone()),
        (Pose::Second, unlock.pressed.clone()),
    ]);
    Ok(Control {
        id: "key-fob".into(),
        kind: ControlKind::TwoWay,
        area: Area::Pair(lock_outline, unlock_outline),
        states,
    })
}

/// A wheel control, mapped into the scene by `placement`.
fn wheel_control(def: &format::WheelControlDef, placement: &Affine) -> Result<Control, String> {
    let hit = path(&def.hit).map_err(|e| format!("wheel.json: control {}: {e}", def.id))?;
    let hit = hit.transformed(placement);
    let kind = kind(def.kind);
    let area = match def.kind {
        format::Kind::Rocker => {
            let split_y = def
                .split_y
                .map(|y| placement.apply(pos2(hit.bounds().center().x, y)).y)
                .ok_or("a rocker without split_y")?;
            Area::SplitOutline { outline: Outline::new(&hit), split_y }
        }
        _ => Area::Outline(Outline::new(&hit)),
    };
    Ok(Control {
        id: def.id.clone(),
        kind,
        area,
        states: states(&def.id, kind, &def.states).map_err(|e| format!("wheel.json: {e}"))?,
    })
}

/// A control's layers by pose, from the artwork's state names: exactly the poses of its kind.
fn states(
    id: &str,
    kind: ControlKind,
    named: &HashMap<String, String>,
) -> Result<HashMap<Pose, String>, String> {
    let poses = kind.poses();
    let states = named
        .iter()
        .map(|(state, layer)| match Pose::parse(state).filter(|pose| poses.contains(pose)) {
            Some(pose) => Ok((pose, layer.clone())),
            None => Err(format!("control {id}: no such state {state:?}")),
        })
        .collect::<Result<HashMap<_, _>, _>>()?;
    match poses.iter().find(|pose| !states.contains_key(pose)) {
        Some(pose) => Err(format!("control {id}: no layer for {pose:?}")),
        None => Ok(states),
    }
}

fn path(commands: &[format::Command]) -> Result<Path, String> {
    let segments = commands
        .iter()
        .map(|command| {
            let p = |k: usize| pos2(command.args[2 * k], command.args[2 * k + 1]);
            Ok(match command.op {
                'M' => Segment::MoveTo(p(0)),
                'L' => Segment::LineTo(p(0)),
                'Q' => Segment::QuadTo(p(0), p(1)),
                'C' => Segment::CubicTo(p(0), p(1), p(2)),
                'Z' => Segment::Close,
                op => return Err(format!("unknown command {op}")),
            })
        })
        .collect::<Result<_, String>>()?;
    Ok(Path { segments })
}

/// A shape as written, in the scene by `placement`. Its `opacity` fades the fill and the stroke
/// each, not the two as one group as in SVG: where a translucent shape's stroke overlaps its own
/// fill, the two blend. The artwork's notes accept that as a subpixel difference.
fn shape(
    def: &ShapeDef,
    gradients: &HashMap<String, GradientDef>,
    placement: &Affine,
) -> Result<Shape, String> {
    let opacity = def.opacity.unwrap_or(1.0);
    let paint = |def: &Option<PaintDef>, alpha: Option<f32>| -> Result<Option<Paint>, String> {
        let Some(def) = def else { return Ok(None) };
        Ok(Some(paint(def, gradients, placement)?.faded(opacity * alpha.unwrap_or(1.0))))
    };
    let scale = placement.length_scale();
    let stroke = paint(&def.stroke, def.stroke_opacity)?.map(|paint| Stroke {
        paint,
        width: def.width.unwrap_or(1.0) * scale,
        cap: def.cap.unwrap_or(Cap::Butt),
        join: def.join.unwrap_or(Join::Miter),
        dash: def.dash.as_ref().map(|dash| dash.iter().map(|d| d * scale).collect()),
    });
    Ok(Shape {
        path: path(&def.commands)?.transformed(placement),
        rule: def.rule.unwrap_or(FillRule::NonZero),
        fill: paint(&def.fill, def.fill_opacity)?,
        stroke,
    })
}

fn paint(
    def: &PaintDef,
    gradients: &HashMap<String, GradientDef>,
    placement: &Affine,
) -> Result<Paint, String> {
    let (name, matrix) = match def {
        PaintDef::Color(hex) => return Ok(Paint::Solid(color(hex, 1.0)?)),
        PaintDef::Gradient { gradient, matrix } => (gradient, matrix),
    };
    let def = gradients.get(name).ok_or_else(|| format!("no gradient {name}"))?;
    let shape = match (def.kind, def.coords.as_slice()) {
        (GradientKind::Linear, &[x1, y1, x2, y2]) => {
            GradientShape::Linear { from: pos2(x1, y1), to: pos2(x2, y2) }
        }
        (GradientKind::Radial, &[cx, cy, r]) => {
            GradientShape::Radial { center: pos2(cx, cy), radius: r }
        }
        _ => return Err(format!("gradient {name}: coordinates don't fit its type")),
    };
    let stops = def
        .stops
        .iter()
        .map(|(offset, hex, alpha)| Ok((*offset, color(hex, *alpha)?)))
        .collect::<Result<_, String>>()?;
    let transform = Affine::from_array(*matrix).then(placement);
    Ok(Paint::Gradient(Gradient { shape, stops, transform }))
}

/// Parses a `#rrggbb` hex colour string into RGB bytes.
pub(super) fn parse_hex_rgb(hex: &str) -> Result<[u8; 3], String> {
    let bad = || format!("not a colour: {hex}");
    let digits = hex
        .strip_prefix('#')
        .filter(|d| d.len() == 6 && d.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(bad)?;
    let value = u32::from_str_radix(digits, 16).map_err(|_| bad())?;
    let [_, r, g, b] = value.to_be_bytes();
    Ok([r, g, b])
}

/// `#rrggbb` with an opacity.
fn color(hex: &str, alpha: f32) -> Result<Color, String> {
    Ok(Color { rgb: parse_hex_rgb(hex)?, alpha })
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
}

impl Shape {
    /// A box the shape's pixels are sure to lie in: its path's bounds, grown by the stroke
    /// (twice its width, for miter joins).
    pub fn bounds(&self) -> Rect {
        let grow = self.stroke.as_ref().map_or(0.0, |s| s.width * 2.0);
        self.path.bounds().expand(grow)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control(id: &str) -> &'static Control {
        artwork().controls.iter().find(|c| c.id == id).unwrap()
    }

    #[test]
    fn a_shifted_personal_backdrop_fails_at_startup() {
        let shifted = BACKGROUND.replace("[1700,132,800,480]", "[1701,132,800,480]");
        assert!(Artwork::parse(Files { background: &shifted, ..EMBEDDED }).is_err());
    }

    #[test]
    fn a_zero_tachometer_limit_fails_at_startup() {
        let stopped = PERSONAL.replace(r#""max":7000"#, r#""max":0"#);
        assert!(Artwork::parse(Files { personal: &stopped, ..EMBEDDED }).is_err());
    }

    #[test]
    fn a_zero_height_temperature_bar_fails_at_startup() {
        let flat = PERSONAL.replace(r#""top":262"#, r#""top":454"#);
        assert!(Artwork::parse(Files { personal: &flat, ..EMBEDDED }).is_err());
    }

    #[test]
    fn missing_personal_readings_and_translated_fields_fail_at_startup() {
        for id in ["trip-range", "temp-heading"] {
            let mut art = Artwork::parse(EMBEDDED).unwrap();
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
        assert_eq!(MotionRecipe::ALL.len(), 10);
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
        assert!(Artwork::parse(Files { pre_start: &wrong_vb, ..EMBEDDED }).is_err());

        let unknown_layer = PRE_START.replace("\"pre-parking-brake\",", "\"pre-nonexistent\",");
        assert!(Artwork::parse(Files { pre_start: &unknown_layer, ..EMBEDDED }).is_err());

        let unknown_welcome = PRE_START.replace("\"pre-welcome-chrome\",", "\"pre-missing\",");
        assert_ne!(unknown_welcome, PRE_START);
        assert!(Artwork::parse(Files { pre_start: &unknown_welcome, ..EMBEDDED }).is_err());

        let bad_local_vb = PRE_START.replace("[0,0,2000,760]", "[0,0,0,760]");
        assert_ne!(bad_local_vb, PRE_START);
        assert!(Artwork::parse(Files { pre_start: &bad_local_vb, ..EMBEDDED }).is_err());

        let unknown_recipe = CLUSTER_MOTION.replace("\"fuel-fill\",", "\"fuel-missing\",");
        assert_ne!(unknown_recipe, CLUSTER_MOTION);
        assert!(Artwork::parse(Files { cluster_motion: &unknown_recipe, ..EMBEDDED }).is_err());

        let empty_recipe = CLUSTER_MOTION.replace(
            "\"service\":[\"service\",\"service-oil\",\"service-distance\",\"service-weeks\"]",
            "\"service\":[]",
        );
        assert_ne!(empty_recipe, CLUSTER_MOTION);
        assert!(Artwork::parse(Files { cluster_motion: &empty_recipe, ..EMBEDDED }).is_err());

        let bad_field_color = CLUSTER_MOTION.replace("\"#ffffff\"", "\"#zzzzzz\"");
        assert_ne!(bad_field_color, CLUSTER_MOTION);
        assert!(Artwork::parse(Files { cluster_motion: &bad_field_color, ..EMBEDDED }).is_err());

        let wrong_motion_vb =
            CLUSTER_MOTION.replace("[0.0,0.0,2688.0,1512.0]", "[0.0,0.0,1000.0,500.0]");
        assert_ne!(wrong_motion_vb, CLUSTER_MOTION);
        assert!(Artwork::parse(Files { cluster_motion: &wrong_motion_vb, ..EMBEDDED }).is_err());

        let missing_brick = CLUSTER_MOTION.replace("\"brick-7\"", "\"brick-99\"");
        assert_ne!(missing_brick, CLUSTER_MOTION);
        assert!(Artwork::parse(Files { cluster_motion: &missing_brick, ..EMBEDDED }).is_err());

        let missing_layer = CLUSTER_MOTION.replace("\"pane-night\"", "\"pane-missing\"");
        assert_ne!(missing_layer, CLUSTER_MOTION);
        let parsed = Artwork::parse(Files { cluster_motion: &missing_layer, ..EMBEDDED })
            .expect("art parses without motion::compose coupling");
        assert!(crate::dashboard::motion::check(&parsed).is_err());

        let wrong_fob_vb = KEY_FOB.replace("2688", "1000");
        assert_ne!(wrong_fob_vb, KEY_FOB);
        assert!(Artwork::parse(Files { key_fob: &wrong_fob_vb, ..EMBEDDED }).is_err());
        let missing_unlock = KEY_FOB.replace("\"unlock\":{", "\"other\":{");
        assert_ne!(missing_unlock, KEY_FOB);
        assert!(Artwork::parse(Files { key_fob: &missing_unlock, ..EMBEDDED }).is_err());
        let extra_draw_order = KEY_FOB.replace("\"drawOrder\":[\"idle\"]", "\"drawOrder\":[]");
        assert_ne!(extra_draw_order, KEY_FOB);
        assert!(Artwork::parse(Files { key_fob: &extra_draw_order, ..EMBEDDED }).is_err());
        let wrong_overhead_vb =
            OVERHEAD.replace("[0.0,0.0,2688.0,1512.0]", "[0.0,0.0,1000.0,500.0]");
        assert_ne!(wrong_overhead_vb, OVERHEAD);
        assert!(Artwork::parse(Files { overhead: &wrong_overhead_vb, ..EMBEDDED }).is_err());
        let missing_indicator = OVERHEAD.replace("\"indicator\":", "\"other\":");
        assert_ne!(missing_indicator, OVERHEAD);
        assert!(Artwork::parse(Files { overhead: &missing_indicator, ..EMBEDDED }).is_err());
        let missing_light_layer = OVERHEAD.replace(
            "\"pressed\":\"oh-indicator-pressed\"",
            "\"pressed\":\"oh-indicator-missing\"",
        );
        assert_ne!(missing_light_layer, OVERHEAD);
        assert!(Artwork::parse(Files { overhead: &missing_light_layer, ..EMBEDDED }).is_err());
        let extra_light_pose = OVERHEAD.replace(
            "\"pressed\":\"oh-indicator-pressed\"}",
            "\"pressed\":\"oh-indicator-pressed\",\"blink\":\"oh-indicator-rest\"}",
        );
        assert_ne!(extra_light_pose, OVERHEAD);
        assert!(Artwork::parse(Files { overhead: &extra_light_pose, ..EMBEDDED }).is_err());
        let mut empty_light_value: serde_json::Value = serde_json::from_str(OVERHEAD).unwrap();
        empty_light_value["layers"]["oh-sos-lit-rest"] = serde_json::json!([]);
        let empty_light = serde_json::to_string(&empty_light_value).unwrap();
        assert!(Artwork::parse(Files { overhead: &empty_light, ..EMBEDDED }).is_err());

        let rocker_in_head_unit = HEAD_UNIT.replacen("\"button\"", "\"rocker\"", 1);
        assert_ne!(rocker_in_head_unit, HEAD_UNIT);
        assert!(Artwork::parse(Files { head_unit: &rocker_in_head_unit, ..EMBEDDED }).is_err());

        let wrong_reg_vb =
            CLUSTER_REGULATION.replace("[0.0,0.0,2688.0,1512.0]", "[0.0,0.0,1000.0,500.0]");
        assert_ne!(wrong_reg_vb, CLUSTER_REGULATION);
        assert!(Artwork::parse(Files { cluster_regulation: &wrong_reg_vb, ..EMBEDDED }).is_err());
        let wrong_replace = CLUSTER_REGULATION.replace("\"cl-cruise\"", "\"cl-speed-limit\"");
        assert_ne!(wrong_replace, CLUSTER_REGULATION);
        assert!(Artwork::parse(Files { cluster_regulation: &wrong_replace, ..EMBEDDED }).is_err());
        let missing_speed = CLUSTER_REGULATION.replace("\"set-180\":", "\"set-181\":");
        assert_ne!(missing_speed, CLUSTER_REGULATION);
        assert!(Artwork::parse(Files { cluster_regulation: &missing_speed, ..EMBEDDED }).is_err());
        let bad_tint = CLUSTER_REGULATION.replace("\"#75ff90\"", "\"#zzzzzz\"");
        assert_ne!(bad_tint, CLUSTER_REGULATION);
        assert!(Artwork::parse(Files { cluster_regulation: &bad_tint, ..EMBEDDED }).is_err());
    }

    #[test]
    fn the_scene_names_the_start_button_and_smart_key_exactly_once() {
        for name in ["hu-start", "key-fob"] {
            let item = format!("\"{name}\",");
            for replacement in [String::new(), item.repeat(2)] {
                let scene = SCENE.replace(&item, &replacement);
                assert!(Artwork::parse(Files { scene: &scene, ..EMBEDDED }).is_err());
            }
        }
    }

    #[test]
    fn a_head_unit_control_cannot_replace_the_smart_key() {
        let conflicting = HEAD_UNIT.replace("\"id\":\"hu-volume\"", "\"id\":\"key-fob\"");
        let result = Artwork::parse(Files { head_unit: &conflicting, ..EMBEDDED });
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
