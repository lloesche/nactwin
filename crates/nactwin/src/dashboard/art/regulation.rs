//! Cruise-control and speed-limiter artwork loaded from `cluster-regulation.json`.
//!
//! Resolves the six ordered recipes (`cruise`/`limit` × `selected`/`active`/`paused`) and the
//! set-speed numeral layers (`set-30`..`set-180`) into a self-contained [`RegulationArt`] value
//! without polluting `Artwork::layers`.

use std::collections::HashMap;

use super::format::{RegulationFile, RegulationRecipe};
use super::geometry::Affine;
use super::{Layer, Paint, Shape, insert_layers, parse_hex_rgb};

/// RGB tints applied to outlined set-speed numerals (`set-30`..`set-180`) in `Active` and `Paused`
/// states. (`selected` is validated on load; `Selected` recipes bake `#b7e5ff` into `unset`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegulationTints {
    pub active: [u8; 3],
    pub paused: [u8; 3],
}

/// Cruise-control and speed-limiter artwork loaded from `cluster-regulation.json`.
#[derive(Debug)]
pub struct RegulationArt {
    /// Pre-resolved shapes for each [`RegulationRecipe`], indexed by [`RegulationRecipe::index`].
    recipes: [Layer; RegulationRecipe::ALL.len()],
    min_kmh: u8,
    max_kmh: u8,
    /// Set-speed numeral layers indexed by `kmh - min_kmh`.
    speeds: Vec<Layer>,
    pub tints: RegulationTints,
}

impl RegulationArt {
    /// Pre-resolved scene-space shapes for one cruise/limiter recipe.
    pub fn recipe(&self, recipe: RegulationRecipe) -> &[Shape] {
        &self.recipes[recipe.index()]
    }

    /// Outlined set-speed numeral shapes (`set-N`) for `kmh`, or empty if out of range.
    pub fn speed_layer(&self, kmh: u8) -> &[Shape] {
        if kmh < self.min_kmh || kmh > self.max_kmh {
            return &[];
        }
        &self.speeds[usize::from(kmh - self.min_kmh)]
    }

    /// Inclusive `(min, max)` km/h range covered by the bundled set-speed numeral layers.
    pub const fn speed_range(&self) -> (u8, u8) {
        (self.min_kmh, self.max_kmh)
    }
}

/// Parses and validates `cluster-regulation.json` into a self-contained [`RegulationArt`].
pub(super) fn parse_regulation(file: RegulationFile) -> Result<RegulationArt, String> {
    if file.replace != "cl-cruise" {
        return Err(format!(
            "cluster-regulation.json: expected replace \"cl-cruise\", got {:?}",
            file.replace
        ));
    }
    let [min_kmh, max_kmh] = file.set_speed.range_kmh;
    if min_kmh == 0 || min_kmh > max_kmh {
        return Err(format!(
            "cluster-regulation.json: invalid setSpeed.rangeKmh {min_kmh}..={max_kmh}"
        ));
    }
    let _selected = parse_hex_rgb(&file.set_speed.tint.selected)?;
    let tints = RegulationTints {
        active: parse_hex_rgb(&file.set_speed.tint.active)?,
        paused: parse_hex_rgb(&file.set_speed.tint.paused)?,
    };

    let mut reg_layers = HashMap::new();
    insert_layers(
        "cluster-regulation.json",
        &file.layers,
        &file.gradients,
        &Affine::IDENTITY,
        &mut reg_layers,
    )?;

    let mut speeds = Vec::with_capacity(usize::from(max_kmh - min_kmh) + 1);
    for kmh in min_kmh..=max_kmh {
        let id = format!("{}{kmh}", file.set_speed.layer_prefix);
        let shapes = reg_layers
            .remove(&id)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("cluster-regulation.json: missing or empty speed layer {id}"))?;
        if shapes.iter().any(|s| {
            matches!(s.fill, Some(Paint::Gradient(_)))
                || matches!(&s.stroke, Some(st) if matches!(st.paint, Paint::Gradient(_)))
        }) {
            return Err(format!(
                "cluster-regulation.json: speed layer {id} must use solid paints for state tinting"
            ));
        }
        speeds.push(shapes);
    }

    let mut recipes: [Layer; RegulationRecipe::ALL.len()] = Default::default();
    for recipe in RegulationRecipe::ALL {
        let Some(ids) = file.recipes.get(&recipe) else {
            return Err(format!("cluster-regulation.json: missing recipe {recipe:?}"));
        };
        if ids.is_empty() {
            return Err(format!("cluster-regulation.json: empty recipe {recipe:?}"));
        }
        let mut resolved = Vec::new();
        for id in ids {
            let Some(shapes) = reg_layers.get(id).filter(|s| !s.is_empty()) else {
                return Err(format!(
                    "cluster-regulation.json: recipe {recipe:?} references missing or empty layer {id}"
                ));
            };
            resolved.extend(shapes.iter().cloned());
        }
        recipes[recipe.index()] = resolved;
    }
    Ok(RegulationArt { recipes, min_kmh, max_kmh, speeds, tints })
}
