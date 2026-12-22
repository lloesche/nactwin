//! The artwork's files as written (`assets/cockpit/README.md`): the scene, the head unit's
//! control poses, the steering-wheel kit, the pre-start upper display, the upper cluster's motion
//! parts, the telematics box's roof panel and the smart key fob overlay. Read with serde; `super`
//! turns them into the typed artwork.

use std::collections::HashMap;
use std::fmt;

use serde::Deserialize;
use serde::de::{self, SeqAccess, Visitor};

use crate::dashboard::motion::timing::Timing;

/// One stop, with its scene transform and continuous hit polygon.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Pose {
    pub matrix: [f32; 6],
    pub degrees: f32,
    pub hit_polygon: Vec<[f32; 2]>,
}

/// Stops in physical gate order.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "UPPERCASE")]
pub struct Positions {
    pub p: Pose,
    pub r: Pose,
    pub n: Pose,
    pub d: Pose,
    pub m: Pose,
}

/// Selector metadata in the commissioned gear-lever drawing.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Drawing {
    pub view_box: [f32; 4],
    pub pivot: [f32; 2],
    pub positions: Positions,
    pub hit_exclusions: Vec<String>,
    pub manual_entry_fraction: f32,
    pub manual_detent: Detent,
}

/// Spring travel and hold threshold for entry into manual mode.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Detent {
    pub hold_fraction: f32,
    pub hold_ms: u64,
    pub travel_degrees: f32,
}

/// `cockpit.json`: the whole scene.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneFile {
    pub view_box: [f32; 4],
    pub gradients: HashMap<String, GradientDef>,
    pub layers: HashMap<String, Vec<ShapeDef>>,
    pub draw_order: Vec<String>,
    /// The LVDS screens' areas, `[x, y, width, height]`.
    pub screens: HashMap<String, [f32; 4]>,
    /// Hit boxes of the scene's controls.
    pub controls: HashMap<String, BoxDef>,
    /// Places the steering-wheel kit's drawing in the scene.
    pub wheel_matrix: [f32; 6],
    pub uart: UartDef,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxDef {
    pub center: [f32; 2],
    pub half_size: [f32; 2],
}

/// The lid, split from the stationary deck at the hinge.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaptopFile {
    pub view_box: [f32; 4],
    pub gradients: HashMap<String, GradientDef>,
    pub layers: HashMap<String, Vec<ShapeDef>>,
    #[serde(flatten)]
    pub lid: Lid,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Lid {
    pub open_hit: [f32; 4],
    pub close_hit: [f32; 4],
    pub duration_ms: f32,
    pub hinge_y: f32,
    pub drop: f32,
    pub deck_start: usize,
}

/// The footwell has its own canvas, clipped under the steering column.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PedalsFile {
    pub view_box: [f32; 4],
    pub gradients: HashMap<String, GradientDef>,
    pub layers: HashMap<String, Vec<ShapeDef>>,
    pub cockpit: Footwell,
    pub controls: PedalControls,
}

#[derive(Debug, Deserialize)]
pub struct PedalControls {
    pub brake: Pedal,
    pub accelerator: Pedal,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pedal {
    pub pivot: [f32; 2],
    pub hit: [f32; 4],
    pub travel: f32,
    pub initial_press: f32,
    pub minimum_held: f32,
    pub full_range_height: f32,
    pub scale_loss: [f32; 2],
    #[serde(default)]
    pub soft_range_height: f32,
    #[serde(default)]
    pub dead_zone_height: f32,
    #[serde(default)]
    pub creep_depth: f32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaddlesFile {
    pub controls: PaddleControls,
    pub reflection_shift: [f32; 2],
}

#[derive(Debug, Deserialize)]
pub struct PaddleControls {
    #[serde(rename = "paddle-left")]
    pub left: Paddle,
    #[serde(rename = "paddle-right")]
    pub right: Paddle,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Paddle {
    pub center: [f32; 2],
    pub chrome_start: usize,
    pub chrome_end: usize,
    pub scale: f32,
    pub pull_ms: f32,
    pub return_ms: f32,
    pub highlight_width: f32,
    pub highlight_opacity: f32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Footwell {
    pub origin: [f32; 2],
    pub scale: f32,
    pub local_offset: PedalOffsets,
}

#[derive(Debug, Deserialize)]
pub struct PedalOffsets {
    pub brake: [f32; 2],
    pub accelerator: [f32; 2],
}

/// The laptop's terminal area.
#[derive(Debug, Deserialize)]
pub struct UartDef {
    pub rect: [f32; 4],
}

/// `head-unit.json`: poses of scene layers, in scene coordinates.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PosesFile {
    pub view_box: [f32; 4],
    pub phases: u8,
    pub gradients: HashMap<String, GradientDef>,
    pub layers: HashMap<String, Vec<ShapeDef>>,
    pub controls: Vec<PoseControlDef>,
    #[serde(default)]
    pub power_rotation: Option<PowerRotationDef>,
}

/// Cumulative rotation metadata for the dashboard volume knob's trailing power symbol.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PowerRotationDef {
    pub pivot: [f32; 2],
    pub push_pivot: [f32; 2],
    pub baked_push_offset: [f32; 2],
    pub degrees_per_phase: f32,
    pub wrap_degrees: f32,
    pub path_index: i32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PoseControlDef {
    /// Also the scene layer the poses replace.
    pub id: String,
    pub kind: Kind,
    /// State name → layer.
    pub states: HashMap<String, String>,
    pub center: [f32; 2],
    pub half_size: [f32; 2],
}

/// `pre-start.json`: the upper instrument panel's pre-start screen in scene coordinates.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreStartFile {
    pub view_box: [f32; 4],
    pub local_view_box: [f32; 4],
    pub local_to_scene: [f32; 6],
    pub gradients: HashMap<String, GradientDef>,
    pub layers: HashMap<String, Vec<ShapeDef>>,
    pub draw_order: Vec<String>,
    pub welcome_order: Vec<String>,
    pub fields: HashMap<String, TextFieldDef>,
}

/// Personal artwork in left-slot coordinates, with ordered layer recipes and lettering boxes.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonalFile {
    pub view_box: [f32; 4],
    pub gradients: HashMap<String, GradientDef>,
    pub layers: HashMap<String, Vec<ShapeDef>>,
    #[serde(flatten)]
    pub geometry: PersonalGeometry,
    pub widgets: WidgetRecipes,
    pub fields: HashMap<String, TextFieldDef>,
}

/// Scene positions and scales authored with the Personal widgets.
#[derive(Debug, Deserialize)]
pub struct PersonalGeometry {
    pub slots: [[f32; 4]; 2],
    pub divider: String,
    pub rpm: Tachometer,
    pub fills: GaugeFills,
}

/// The needle rotates clockwise from its zero position about the fixed pivot.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tachometer {
    pub pivot: [f32; 2],
    pub clockwise_degrees_per1000: f32,
    pub max: f32,
}

/// Both temperature bars fill upwards between the same limits.
#[derive(Debug, Deserialize)]
pub struct GaugeFills {
    pub top: f32,
    pub bottom: f32,
}

/// One full-width field with sparse tinted tiles and diagonal hatching.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonalBackground {
    pub pane: [f32; 4],
    pub view_box: [f32; 4],
    pub gradients: HashMap<String, GradientDef>,
    pub layers: HashMap<String, Vec<ShapeDef>>,
    pub draw_order: Vec<String>,
    pub theme_fills: HashMap<String, String>,
}

/// Ordered drawing layers in the four instrument recipes. Navigation is a video feed.
#[derive(Debug, Deserialize)]
pub struct WidgetRecipes {
    #[serde(rename = "Sofortinformationen")]
    pub trip: Vec<String>,
    #[serde(rename = "Motortemperat.")]
    pub temperature: Vec<String>,
    #[serde(rename = "Fahrassistenz")]
    pub assistance: Vec<String>,
    #[serde(rename = "Drehzahlmesser")]
    pub rpm: Vec<String>,
}

/// Named ordered layer recipes in `cluster-motion.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MotionRecipe {
    Assist,
    Split,
    AssistAcc,
    SplitAcc,
    Anzeigen,
    Service,
    SelfTest,
    Bulbs,
    Fuel,
    Type,
    RevStrip,
    SpeedStrip,
}

impl MotionRecipe {
    pub const ALL: [Self; 12] = [
        Self::Assist,
        Self::Split,
        Self::AssistAcc,
        Self::SplitAcc,
        Self::Anzeigen,
        Self::Service,
        Self::SelfTest,
        Self::Bulbs,
        Self::Fuel,
        Self::Type,
        Self::RevStrip,
        Self::SpeedStrip,
    ];
}

/// Calibration and clip window for one moving scale strip in `cluster-motion.json`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StripDef {
    pub recipe: MotionRecipe,
    pub clip: [f32; 4],
    pub pointer: String,
    pub pointer_y: f32,
    pub zero_y: f32,
    pub step: f32,
    pub pitch: f32,
    pub max: f32,
}

#[derive(Debug, Deserialize)]
pub struct StripsDef {
    pub rpm: StripDef,
    pub kmh: StripDef,
}

/// `cluster-motion.json`: independent upper-cluster animation parts, layer recipes, text boxes,
/// moving scale strips, and measured timing tables.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MotionFile {
    pub view_box: [f32; 4],
    pub gradients: HashMap<String, GradientDef>,
    pub layers: HashMap<String, Vec<ShapeDef>>,
    pub recipes: HashMap<MotionRecipe, Vec<String>>,
    pub fields: HashMap<String, TextFieldDef>,
    pub strips: StripsDef,
    pub timing: Timing,
}

/// Named ordered layer recipes in `cluster-regulation.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RegulationRecipe {
    CruiseSelected,
    LimitSelected,
    CruiseActive,
    LimitActive,
    CruisePaused,
    LimitPaused,
}

impl RegulationRecipe {
    pub const ALL: [Self; 6] = [
        Self::CruiseSelected,
        Self::LimitSelected,
        Self::CruiseActive,
        Self::LimitActive,
        Self::CruisePaused,
        Self::LimitPaused,
    ];

    pub const fn index(self) -> usize {
        match self {
            Self::CruiseSelected => 0,
            Self::LimitSelected => 1,
            Self::CruiseActive => 2,
            Self::LimitActive => 3,
            Self::CruisePaused => 4,
            Self::LimitPaused => 5,
        }
    }
}

/// `cluster-regulation.json`: cruise control and speed limiter indicator recipes, set-speed
/// numeral layers (`set-30`..`set-180`), and per-state tint colours replacing `cl-cruise`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegulationFile {
    pub view_box: [f32; 4],
    pub gradients: HashMap<String, GradientDef>,
    pub layers: HashMap<String, Vec<ShapeDef>>,
    pub recipes: HashMap<RegulationRecipe, Vec<String>>,
    pub replace: String,
    pub set_speed: RegulationSetSpeedDef,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegulationSetSpeedDef {
    pub range_kmh: [u8; 2],
    pub layer_prefix: String,
    pub tint: RegulationTintDef,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegulationTintDef {
    pub selected: String,
    pub active: String,
    pub paused: String,
}

/// Outlined text metrics shared by `personal-widgets.json`, `cluster-motion.json`, and
/// `pre-start.json`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextFieldDef {
    pub text: String,
    pub face: crate::dashboard::cluster_fonts::FaceKey,
    pub ink_box: [f32; 4],
    pub color: String,
    #[serde(default)]
    pub layer: Option<String>,
}

/// `overhead.json`: the telematics box's roof panel in scene coordinates: a base drawing,
/// its buttons' poses and posed lighting overlays, drawn over the scene where the car has the
/// box.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OverheadFile {
    pub view_box: [f32; 4],
    /// The layer under the buttons' poses.
    pub base: String,
    pub gradients: HashMap<String, GradientDef>,
    pub layers: HashMap<String, Vec<ShapeDef>>,
    pub controls: Vec<PoseControlDef>,
    pub lights: OverheadLights,
}

/// Posed lighting overlays for the overhead console: the two button backlights and the recessed
/// SOS status indicator.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverheadLights {
    pub assistance: LightPoses,
    pub sos: LightPoses,
    pub indicator: LightPoses,
}

/// Rest and pressed overlay layer IDs for one overhead light.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LightPoses {
    pub rest: String,
    pub pressed: String,
}

/// `key-fob.json`: the smart key fob resting over the backup reader slot in scene coordinates:
/// three complete overlay layers (`idle`, `lock-pressed`, `unlock-pressed`) and the closed hit
/// outlines of its lock and unlock buttons.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyFobFile {
    pub view_box: [f32; 4],
    pub gradients: HashMap<String, GradientDef>,
    pub layers: HashMap<String, Vec<ShapeDef>>,
    pub controls: HashMap<String, KeyFobControlDef>,
    pub draw_order: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyFobControlDef {
    pub pressed: String,
    pub outline: Vec<Command>,
}

/// `wheel.json`: the steering wheel in its own coordinates.
#[derive(Debug, Deserialize)]
pub struct WheelFile {
    /// The layer under the controls' poses.
    pub base: String,
    pub phases: u8,
    pub gradients: HashMap<String, GradientDef>,
    pub layers: HashMap<String, Vec<ShapeDef>>,
    /// In drawing order.
    pub controls: Vec<WheelControlDef>,
}

#[derive(Debug, Deserialize)]
pub struct WheelControlDef {
    pub id: String,
    pub kind: Kind,
    pub states: HashMap<String, String>,
    /// For a rocker: its `plus` end is above this height, `minus` below.
    #[serde(default)]
    pub split_y: Option<f32>,
    /// The outline that takes the pointer.
    pub hit: Vec<Command>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Button,
    Rocker,
    Roller,
    Knob,
}

#[derive(Debug, Deserialize)]
pub struct GradientDef {
    #[serde(rename = "type")]
    pub kind: GradientKind,
    /// Linear: `[x1, y1, x2, y2]`; radial: `[cx, cy, r]`.
    pub coords: Vec<f32>,
    /// `[offset, "#rrggbb", opacity]`.
    pub stops: Vec<(f32, String, f32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GradientKind {
    Linear,
    Radial,
}

/// One path and how it is painted.
#[derive(Debug, Deserialize)]
pub struct ShapeDef {
    pub commands: Vec<Command>,
    #[serde(default)]
    pub fill: Option<PaintDef>,
    #[serde(default)]
    pub stroke: Option<PaintDef>,
    #[serde(default)]
    pub width: Option<f32>,
    #[serde(default)]
    pub rule: Option<FillRule>,
    #[serde(default)]
    pub opacity: Option<f32>,
    #[serde(default)]
    pub fill_opacity: Option<f32>,
    #[serde(default)]
    pub stroke_opacity: Option<f32>,
    #[serde(default)]
    pub cap: Option<Cap>,
    #[serde(default)]
    pub join: Option<Join>,
    #[serde(default)]
    pub dash: Option<Vec<f32>>,
}

/// A colour, `"#rrggbb"`, or a gradient from the file's table placed by a matrix.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum PaintDef {
    Color(String),
    Gradient {
        gradient: String,
        #[serde(default = "identity")]
        matrix: [f32; 6],
    },
}

fn identity() -> [f32; 6] {
    [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FillRule {
    #[serde(rename = "nonzero")]
    NonZero,
    #[serde(rename = "evenodd")]
    EvenOdd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Cap {
    Butt,
    Round,
    Square,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Join {
    Miter,
    Round,
    Bevel,
}

/// A drawing command: `["M", x, y]`, `["L", x, y]`, `["Q", cx, cy, x, y]`,
/// `["C", c1x, c1y, c2x, c2y, x, y]` or `["Z"]`.
#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub op: char,
    pub args: Vec<f32>,
}

impl Command {
    /// How many numbers each command takes.
    fn arity(op: char) -> Option<usize> {
        match op {
            'M' | 'L' => Some(2),
            'Q' => Some(4),
            'C' => Some(6),
            'Z' => Some(0),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for Command {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct CommandVisitor;

        impl<'de> Visitor<'de> for CommandVisitor {
            type Value = Command;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a drawing command such as [\"M\", x, y]")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Command, A::Error> {
                let name: String =
                    seq.next_element()?.ok_or_else(|| de::Error::invalid_length(0, &self))?;
                let mut chars = name.chars();
                let (Some(op), None) = (chars.next(), chars.next()) else {
                    return Err(de::Error::custom(format!("unknown command {name:?}")));
                };
                let arity = Command::arity(op)
                    .ok_or_else(|| de::Error::custom(format!("unknown command {name:?}")))?;
                let mut args = Vec::with_capacity(arity);
                while let Some(arg) = seq.next_element::<f32>()? {
                    args.push(arg);
                }
                if args.len() != arity {
                    return Err(de::Error::custom(format!(
                        "{op} takes {arity} numbers, got {}",
                        args.len()
                    )));
                }
                Ok(Command { op, args })
            }
        }

        deserializer.deserialize_seq(CommandVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_read_with_their_arguments() {
        let commands: Vec<Command> =
            serde_json::from_str(r#"[["M", 1, 2.5], ["C", 1, 2, 3, 4, 5, 6], ["Z"]]"#).unwrap();
        assert_eq!(commands[0], Command { op: 'M', args: vec![1.0, 2.5] });
        assert_eq!(commands[1].args.len(), 6);
        assert_eq!(commands[2], Command { op: 'Z', args: vec![] });
        assert!(serde_json::from_str::<Command>(r#"["Q", 1, 2]"#).is_err(), "too few");
        assert!(serde_json::from_str::<Command>(r#"["A", 1, 2]"#).is_err(), "no arcs");
    }

    #[test]
    fn paints_are_colours_gradients_or_nothing() {
        let shape: ShapeDef = serde_json::from_str(
            r##"{"commands": [], "fill": {"gradient": "g", "matrix": [1, 0, 0, 1, 5, 6]},
                "stroke": "#102030", "cap": "round", "rule": "evenodd"}"##,
        )
        .unwrap();
        assert!(matches!(shape.fill, Some(PaintDef::Gradient { matrix: [.., 5.0, 6.0], .. })));
        assert!(matches!(shape.stroke, Some(PaintDef::Color(ref c)) if c == "#102030"));
        assert_eq!((shape.cap, shape.rule), (Some(Cap::Round), Some(FillRule::EvenOdd)));
        let bare: ShapeDef = serde_json::from_str(r#"{"commands": [], "fill": null}"#).unwrap();
        assert!(bare.fill.is_none() && bare.stroke.is_none());
    }
}
