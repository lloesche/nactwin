//! Text-field parsing and startup validation shared by `personal-widgets.json`,
//! `cluster-motion.json`, and `pre-start.json`.

use std::collections::HashMap;

use eframe::egui::{Color32, Rect};

use super::format::{PreStartFile, TextFieldDef};
use super::geometry::Affine;
use super::{Layer, parse_hex_rgb, rect};
use crate::dashboard::cluster_fonts::FaceKey;

/// Sub-unit rounding tolerance when verifying that `pre-start.json`'s `localToScene` affine maps
/// `localViewBox` inside the `2688 × 1512` scene rectangle.
const LOCAL_MAP_TOLERANCE: f32 = 0.5;

/// Lettering metadata from `cluster-motion.json` (scene units), `pre-start.json` (mapped to scene
/// units via `localToScene`), or `personal-widgets.json` (slot-local units).
#[derive(Clone, Debug, PartialEq)]
pub struct TextField {
    pub text: String,
    pub face: FaceKey,
    pub ink_box: Rect,
    pub color: Color32,
    pub layer: Option<String>,
}

pub(super) fn parse_pre_start_fields(
    pre_start: &PreStartFile,
    scene_rect: Rect,
) -> Result<HashMap<String, TextField>, String> {
    let local_vb =
        finite_positive_rect("pre-start.json", "localViewBox", pre_start.local_view_box)?;
    if !pre_start.local_to_scene.iter().all(|v| v.is_finite()) {
        return Err("pre-start.json: localToScene contains non-finite values".into());
    }
    let placement = Affine::from_array(pre_start.local_to_scene);
    let mapped_vb = transform_rect(&placement, local_vb);
    if !mapped_vb.is_positive() || !scene_rect.contains_rect(mapped_vb.shrink(LOCAL_MAP_TOLERANCE))
    {
        return Err("pre-start.json: localToScene does not map localViewBox into the scene".into());
    }
    parse_text_fields("pre-start.json", &pre_start.fields, &placement, Some(local_vb))
}

pub(super) fn parse_text_fields(
    file: &str,
    defs: &HashMap<String, TextFieldDef>,
    placement: &Affine,
    local_bounds: Option<Rect>,
) -> Result<HashMap<String, TextField>, String> {
    defs.iter()
        .map(|(name, def)| {
            let raw = finite_positive_rect(file, name, def.ink_box)?;
            if let Some(bounds) = local_bounds
                && !bounds.contains_rect(raw)
            {
                return Err(format!("{file}: field {name} inkBox lies outside localViewBox"));
            }
            let ink_box = transform_rect(placement, raw);
            if !ink_box.is_positive() {
                return Err(format!("{file}: field {name} maps to a degenerate inkBox"));
            }
            let [r, g, b] =
                parse_hex_rgb(&def.color).map_err(|e| format!("{file}: field {name}: {e}"))?;
            Ok((
                name.clone(),
                TextField {
                    text: def.text.clone(),
                    face: def.face,
                    ink_box,
                    color: Color32::from_rgb(r, g, b),
                    layer: def.layer.clone(),
                },
            ))
        })
        .collect()
}

pub(super) fn validate_text_fields(
    file: &str,
    fields: &HashMap<String, TextField>,
    bounds: Rect,
    layers: &HashMap<String, Layer>,
    allow_offscreen: impl Fn(&str) -> bool,
) -> Result<(), String> {
    if fields.is_empty() {
        return Err(format!("{file}: fields must not be empty"));
    }
    for (name, field) in fields {
        if field.text.trim().is_empty()
            || !field.ink_box.is_positive()
            || (!allow_offscreen(name) && !bounds.contains_rect(field.ink_box))
        {
            return Err(format!("{file}: invalid text field {name}"));
        }
        if let Some(layer) = &field.layer
            && layers.get(layer).is_none_or(Vec::is_empty)
        {
            return Err(format!(
                "{file}: text field {name} references missing or empty layer {layer}"
            ));
        }
    }
    Ok(())
}

fn finite_positive_rect(file: &str, label: &str, [x, y, w, h]: [f32; 4]) -> Result<Rect, String> {
    if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
        return Err(format!("{file}: invalid bounds for {label}"));
    }
    Ok(rect([x, y, w, h]))
}

fn transform_rect(affine: &Affine, r: Rect) -> Rect {
    Rect::from_points(&[
        affine.apply(r.left_top()),
        affine.apply(r.right_top()),
        affine.apply(r.right_bottom()),
        affine.apply(r.left_bottom()),
    ])
}
