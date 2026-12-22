//! Loads and cross-validates the cockpit's JSON artwork files (`assets/cockpit`) into a
//! typed [`Artwork`] ready for rasterisation and hit testing.

use std::collections::HashMap;

use eframe::egui::{Color32, Pos2, Rect, pos2, vec2};

use super::format::{self, GradientDef, GradientKind, MotionRecipe, PaintDef, ShapeDef};
use super::geometry::{Affine, Outline, Path, Segment};
use super::regulation::parse_regulation;
use super::text::{parse_pre_start_fields, parse_text_fields, validate_text_fields};
use super::{
    Area, Artwork, Cap, Color, Control, ControlKind, FillRule, Gradient, GradientShape, Item, Join,
    Layer, PERSONAL_BACKGROUND, PHASES, Paint, Pose, RotatingCap, STEERING_WHEEL, Shape, Stroke,
};
use crate::dashboard::motion::timing::BRICK_COLORS;

pub(super) const SCENE: &str = include_str!("../../../assets/cockpit/cockpit.json");
pub(super) const HEAD_UNIT: &str = include_str!("../../../assets/cockpit/head-unit.json");
pub(super) const LEVER: &str = include_str!("../../../assets/cockpit/gear-lever.json");
pub(super) const WHEEL: &str = include_str!("../../../assets/cockpit/wheel.json");
pub(super) const PRE_START: &str = include_str!("../../../assets/cockpit/pre-start.json");
pub(super) const CLUSTER_MOTION: &str = include_str!("../../../assets/cockpit/cluster-motion.json");
pub(super) const CLUSTER_REGULATION: &str =
    include_str!("../../../assets/cockpit/cluster-regulation.json");
pub(super) const OVERHEAD: &str = include_str!("../../../assets/cockpit/overhead.json");
pub(super) const KEY_FOB: &str = include_str!("../../../assets/cockpit/key-fob.json");
pub(super) const PERSONAL: &str = include_str!("../../../assets/cockpit/personal-widgets.json");
pub(super) const BACKGROUND: &str =
    include_str!("../../../assets/cockpit/personal-background.json");

/// Tolerance in scene units / degrees when checking derived metadata invariants.
const METADATA_TOLERANCE: f32 = 1e-3;
/// Upper bound on discrete orientations per full 360° turn for a rotating cap sprite cache.
const MAX_STEPS_PER_TURN: u16 = 360;

pub(super) struct Files<'a> {
    pub(super) lid: &'a str,
    pub(super) pedals: &'a str,
    pub(super) paddles: &'a str,
    pub(super) scene: &'a str,
    pub(super) head_unit: &'a str,
    pub(super) lever: &'a str,
    pub(super) wheel: &'a str,
    pub(super) pre_start: &'a str,
    pub(super) cluster_motion: &'a str,
    pub(super) cluster_regulation: &'a str,
    pub(super) overhead: &'a str,
    pub(super) key_fob: &'a str,
    pub(super) personal: &'a str,
    pub(super) background: &'a str,
}

pub(super) const EMBEDDED: Files<'static> = Files {
    lid: include_str!("../../../assets/cockpit/laptop-lid.json"),
    paddles: include_str!("../../../assets/cockpit/paddles.json"),
    pedals: include_str!("../../../assets/cockpit/pedals.json"),
    scene: SCENE,
    head_unit: HEAD_UNIT,
    lever: LEVER,
    wheel: WHEEL,
    pre_start: PRE_START,
    cluster_motion: CLUSTER_MOTION,
    cluster_regulation: CLUSTER_REGULATION,
    overhead: OVERHEAD,
    key_fob: KEY_FOB,
    personal: PERSONAL,
    background: BACKGROUND,
};

pub(super) fn parse(files: Files<'_>) -> Result<Artwork, String> {
    let laptop: format::LaptopFile = read("laptop-lid.json", files.lid)?;
    let paddles: format::PaddlesFile = read("paddles.json", files.paddles)?;
    let mut pedals: format::PedalsFile = read("pedals.json", files.pedals)?;
    let scene: format::SceneFile = read("cockpit.json", files.scene)?;
    let head_unit: format::PosesFile = read("head-unit.json", files.head_unit)?;
    let mut lever: format::Drawing = read("gear-lever.json", files.lever)?;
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
        ("laptop-lid.json", laptop.view_box),
        ("gear-lever.json", lever.view_box),
        ("head-unit.json", head_unit.view_box),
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
        ("laptop-lid.json", &laptop.layers, &laptop.gradients, &in_scene),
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
    let lid = laptop.lid;
    let count = layers.get("laptop").map_or(0, Vec::len);
    if !(1..count).contains(&lid.deck_start)
        || !layers.contains_key("laptop-closed")
        || lid.duration_ms <= 0.0
    {
        return Err("laptop-lid.json: invalid deck split, closed edge or duration".into());
    }
    let [x, y] = pedals.cockpit.origin;
    let scale = pedals.cockpit.scale;
    let offsets = pedals.cockpit.local_offset;
    let footwell = Rect::from_min_size(pos2(x, y), rect(pedals.view_box).size() * scale);
    for (name, [dx, dy], control) in [
        ("brake", offsets.brake, &mut pedals.controls.brake),
        ("accelerator", offsets.accelerator, &mut pedals.controls.accelerator),
    ] {
        let paths =
            pedals.layers.get(name).ok_or_else(|| format!("pedals.json: missing {name}"))?;
        let placement =
            Affine::from_array([scale, 0.0, 0.0, scale, x + dx * scale, y + dy * scale]);
        control.pivot = placement.apply(control.pivot.into()).into();
        let [left, top, w, h] = control.hit;
        let corner = placement.apply(pos2(left, top));
        control.hit = [corner.x, corner.y, w * scale, h * scale];
        control.travel *= scale;
        insert_layer("pedals.json", name, paths, &pedals.gradients, &placement, &mut layers)?;
    }
    for (name, pose) in
        [("paddle-left", &paddles.controls.left), ("paddle-right", &paddles.controls.right)]
    {
        let lip = layers.get(name).and_then(|layer| layer.get(pose.chrome_start..pose.chrome_end));
        if lip.is_none_or(|paths| paths.len() < 2) {
            return Err(format!("paddles.json: missing chrome on {name}"));
        }
    }
    lever.hit_exclusions.retain(|id| id != STEERING_WHEEL && id != super::VOLUME_EMBOSS);
    for id in &lever.hit_exclusions {
        if !layers.contains_key(id) {
            return Err(format!("gear-lever.json: missing layer {id}"));
        }
    }
    let personal_layers = parse_personal(&personal, &background, navigation, &mut layers)?;
    let regulation = parse_regulation(cluster_regulation)?;
    let scene_rect = Rect::from_min_size(Pos2::ZERO, vec2(scene.view_box[2], scene.view_box[3]));
    let pre_start_fields = parse_pre_start_fields(&pre_start, scene_rect)?;
    let motion_fields =
        parse_text_fields("cluster-motion.json", &cluster_motion.fields, &in_scene, None)?;
    let widget_fields =
        parse_text_fields("personal-widgets.json", &personal.fields, &in_scene, None)?
            .into_iter()
            .map(|(name, field)| {
                let layer = field
                    .layer
                    .clone()
                    .ok_or_else(|| format!("personal-widgets.json: field {name} missing layer"))?;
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
    let mut rotating_caps = 0usize;
    for id in ["hu-start", "hu-volume", "key-fob"] {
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
            let mut control = posed_control(def).map_err(|e| format!("head-unit.json: {e}"))?;
            if let Some(rot) = &head_unit.power_rotation
                && control.kind == ControlKind::Knob
            {
                control.rotating_cap = Some(split_rotating_cap(&control, rot, &mut layers)?);
                rotating_caps += 1;
            }
            order.push(Item::Control(controls.len()));
            controls.push(control);
        } else {
            order.push(Item::Layer(id));
        }
    }
    if head_unit.power_rotation.is_some() && rotating_caps != 1 {
        return Err(format!(
            "head-unit.json: powerRotation requires exactly one knob control, found {rotating_caps}"
        ));
    }
    let mut overhead_order = vec![Item::Layer(overhead.base)];
    for def in &overhead.controls {
        overhead_order.push(Item::Control(controls.len()));
        controls.push(posed_control(def).map_err(|e| format!("overhead.json: {e}"))?);
    }

    let artwork = Artwork {
        wheel_base: wheel.base,
        size: vec2(scene.view_box[2], scene.view_box[3]),
        lid,
        footwell,
        pedals: pedals.controls,
        paddles,
        lever,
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
        motion_strips: parse_motion_strips(cluster_motion.strips, scene_rect)?,
        motion_timing,
        brick_colors,
        regulation,
    };
    check(&artwork)?;
    Ok(artwork)
}

/// Validates `head-unit.json`'s `powerRotation` metadata and peels the trailing power symbol off
/// every pose layer of `control`, returning the standalone [`RotatingCap`] shared across all
/// released and pressed states.
fn split_rotating_cap(
    control: &Control,
    def: &format::PowerRotationDef,
    layers: &mut HashMap<String, Layer>,
) -> Result<RotatingCap, String> {
    let all_finite = def
        .pivot
        .iter()
        .chain(&def.push_pivot)
        .chain(&def.baked_push_offset)
        .chain(&[def.degrees_per_phase, def.wrap_degrees])
        .all(|v| v.is_finite());
    if !all_finite {
        return Err("head-unit.json: powerRotation values must be finite".into());
    }
    if def.degrees_per_phase <= 0.0 || def.wrap_degrees <= 0.0 {
        return Err("head-unit.json: powerRotation angles must be positive".into());
    }
    if (def.degrees_per_phase * f32::from(PHASES) - def.wrap_degrees).abs() > METADATA_TOLERANCE {
        return Err(format!(
            "head-unit.json: powerRotation wrapDegrees {} does not match {} × degreesPerPhase {}",
            def.wrap_degrees, PHASES, def.degrees_per_phase
        ));
    }
    let steps_f = 360.0 / f64::from(def.degrees_per_phase);
    let rounded = steps_f.round();
    if !rounded.is_finite()
        || rounded < f64::from(PHASES)
        || rounded > f64::from(MAX_STEPS_PER_TURN)
        || (rounded * f64::from(def.degrees_per_phase) - 360.0).abs()
            > f64::from(METADATA_TOLERANCE)
    {
        return Err(format!(
            "head-unit.json: powerRotation degreesPerPhase {} must divide 360° into at most {} steps",
            def.degrees_per_phase, MAX_STEPS_PER_TURN
        ));
    }
    let steps_per_turn = rounded as u16;
    let pivot = pos2(def.pivot[0], def.pivot[1]);
    let push_pivot = pos2(def.push_pivot[0], def.push_pivot[1]);
    let baked_push_offset = vec2(def.baked_push_offset[0], def.baked_push_offset[1]);
    let push_offset = push_pivot - pivot;
    if (push_offset - baked_push_offset).length() > METADATA_TOLERANCE {
        return Err(format!(
            "head-unit.json: powerRotation pushPivot {push_pivot:?} - pivot {pivot:?} \
             does not match bakedPushOffset {baked_push_offset:?}"
        ));
    }
    if def.path_index != -1 {
        return Err(format!(
            "head-unit.json: powerRotation pathIndex must be -1 (trailing path), got {}",
            def.path_index
        ));
    }

    let mut popped: HashMap<Pose, Shape> = HashMap::with_capacity(control.states.len());
    for (&pose, layer_id) in &control.states {
        let shapes = layers
            .get_mut(layer_id)
            .ok_or_else(|| format!("head-unit.json: missing volume pose layer {layer_id}"))?;
        if shapes.len() < 2 {
            return Err(format!(
                "head-unit.json: volume pose {pose:?} ({layer_id}) needs knob body and trailing power symbol"
            ));
        }
        let symbol = shapes.pop().expect("checked len >= 2");
        popped.insert(pose, symbol);
    }

    let free0 = popped[&Pose::Turned { pushed: false, phase: 0 }].clone();
    for phase in 0..PHASES {
        let free = &popped[&Pose::Turned { pushed: false, phase }];
        let push = &popped[&Pose::Turned { pushed: true, phase }];
        let delta = push.bounds().center() - free.bounds().center();
        if (delta - push_offset).length() > 1e-2 {
            return Err(format!(
                "head-unit.json: push-{phase} power symbol offset {delta:?} disagrees with \
                 pushPivot - pivot {push_offset:?}"
            ));
        }
    }

    Ok(RotatingCap {
        symbol: free0,
        pivot,
        push_offset,
        degrees_per_phase: def.degrees_per_phase,
        steps_per_turn,
    })
}

/// Every layer the drawing names exists, and every control's kind matches its hit area.
fn check(art: &Artwork) -> Result<(), String> {
    for control in &art.controls {
        let two_way_area = matches!(control.area, Area::SplitOutline { .. } | Area::Pair(..));
        if (control.kind == ControlKind::TwoWay) != two_way_area {
            return Err(format!(
                "control {}: kind {:?} does not match area {:?}",
                control.id, control.kind, control.area
            ));
        }
    }
    for id in art.overhead_lights.layer_ids() {
        if art.layers.get(id).is_none_or(Vec::is_empty) {
            return Err(format!("overhead.json: missing or empty light layer {id}"));
        }
    }
    let named = art.order.iter().chain(&art.overhead).filter_map(|item| match item {
        Item::Layer(id) => Some(id.as_str()),
        Item::Control(_) => None,
    });
    let pre_start = art.pre_start.iter().map(String::as_str);
    let posed = art.controls.iter().flat_map(|c| c.states.values().map(String::as_str));
    if let Some(id) = named.chain(pre_start).chain(posed).find(|id| !art.layers.contains_key(*id)) {
        return Err(format!("no layer {id}"));
    }
    if art.welcome_order.is_empty() {
        return Err("pre-start.json: welcomeOrder must not be empty".into());
    }
    for id in &art.welcome_order {
        if art.layer(id).is_empty() {
            return Err(format!("pre-start.json: welcomeOrder layer {id} is missing or empty"));
        }
    }
    for recipe in MotionRecipe::ALL {
        let Some(ids) = art.motion_recipes.get(&recipe) else {
            return Err(format!("cluster-motion.json: missing recipe {recipe:?}"));
        };
        if ids.is_empty() {
            return Err(format!("cluster-motion.json: empty recipe {recipe:?}"));
        }
        for id in ids {
            if art.layer(id).is_empty() {
                return Err(format!(
                    "cluster-motion.json: recipe {recipe:?} references missing or empty layer {id}"
                ));
            }
        }
    }
    let scene_rect = Rect::from_min_size(Pos2::ZERO, art.size);
    for (name, strip) in [("rpm", &art.motion_strips.rpm), ("kmh", &art.motion_strips.kmh)] {
        if art.layer(&strip.pointer).is_empty() {
            return Err(format!(
                "cluster-motion.json: strips.{name} pointer layer {} is missing or empty",
                strip.pointer
            ));
        }
    }
    let strip_layers: std::collections::HashSet<&str> =
        [MotionRecipe::RevStrip, MotionRecipe::SpeedStrip]
            .into_iter()
            .flat_map(|r| art.recipe(r).iter().map(String::as_str))
            .collect();
    validate_text_fields(
        "cluster-motion.json",
        &art.motion_fields,
        scene_rect,
        &art.layers,
        |name| strip_layers.contains(name),
    )?;
    validate_text_fields("pre-start.json", &art.pre_start_fields, scene_rect, &art.layers, |_| {
        false
    })?;
    Ok(())
}

fn parse_motion_strips(
    strips: format::StripsDef,
    scene_rect: Rect,
) -> Result<super::MotionStrips, String> {
    let parse_one = |name: &str, def: format::StripDef| -> Result<super::StripSpec, String> {
        let clip = rect(def.clip);
        let finite = def.clip.iter().all(|v| v.is_finite())
            && [def.pointer_y, def.zero_y, def.step, def.pitch, def.max]
                .iter()
                .all(|v| v.is_finite());
        if !finite
            || !clip.is_positive()
            || !scene_rect.contains_rect(clip)
            || def.step <= 0.0
            || def.pitch <= 0.0
            || def.max <= 0.0
        {
            return Err(format!("cluster-motion.json: invalid strips.{name} calibration"));
        }
        Ok(super::StripSpec {
            recipe: def.recipe,
            clip,
            pointer: def.pointer,
            pointer_y: def.pointer_y,
            zero_y: def.zero_y,
            step: def.step,
            pitch: def.pitch,
            max: def.max,
        })
    };
    Ok(super::MotionStrips {
        rpm: parse_one("rpm", strips.rpm)?,
        kmh: parse_one("kmh", strips.kmh)?,
    })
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

pub(super) fn insert_layers(
    file: &str,
    defs: &HashMap<String, Vec<ShapeDef>>,
    gradients: &HashMap<String, GradientDef>,
    placement: &Affine,
    target: &mut HashMap<String, Layer>,
) -> Result<(), String> {
    for (id, shapes) in defs {
        insert_layer(file, id, shapes, gradients, placement, target)?;
    }
    Ok(())
}

fn insert_layer(
    file: &str,
    id: &str,
    shapes: &[ShapeDef],
    gradients: &HashMap<String, GradientDef>,
    placement: &Affine,
    target: &mut HashMap<String, Layer>,
) -> Result<(), String> {
    let shapes = shapes
        .iter()
        .map(|def| shape(def, gradients, placement))
        .collect::<Result<Layer, _>>()
        .map_err(|e| format!("{file}: layer {id}: {e}"))?;
    if target.insert(id.to_owned(), shapes).is_some() {
        return Err(format!("{file}: layer {id} is defined twice"));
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

pub(in crate::dashboard) fn rect([x, y, w, h]: [f32; 4]) -> Rect {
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
        rotating_cap: None,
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
        rotating_cap: None,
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
        rotating_cap: None,
    })
}

/// A control's layers by pose, from the artwork's state names: exactly the poses of its kind.
pub(super) fn states(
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
pub(super) fn shape(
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
pub(in crate::dashboard) fn parse_hex_rgb(hex: &str) -> Result<[u8; 3], String> {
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
pub(super) fn color(hex: &str, alpha: f32) -> Result<Color, String> {
    Ok(Color { rgb: parse_hex_rgb(hex)?, alpha })
}
