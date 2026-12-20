//! Dynamic perceptual (OKLCH) recolouring for the 12-inch panoramic instrument cluster.
//!
//! # Recolouring rule
//!
//! Every head-unit colour theme is described solely by three touchscreen defining colours extracted
//! at runtime by [`nac_image::theme`]: `header_fill`, `accent`, and `background`. From their OKLCH
//! coordinates `(Lh, Ch, Hh)`, `(La, Ca, Ha)`, and `(Lb, Cb, Hb)`, [`ClusterPalette::derive`]
//! computes the full cluster palette without theme-ID branching or per-theme artwork:
//!
//! 1. **Header bar mode (`DARK_HEADER_LIGHTNESS_MAX`):**
//!    - When `Lh < DARK_HEADER_LIGHTNESS_MAX` (fitted to the filmed red theme, which has a black
//!      touchscreen header), the cluster renders a dark charcoal header gradient (`HEADER_DARK_*`)
//!      with a crisp opaque bottom accent stripe at hue `Ha`, widened upward to
//!      [`DARK_HEADER_STRIPE_HEIGHT`].
//!    - Otherwise (fitted to the filmed orange/teal, blue, and brown themes), the cluster tints
//!      the full header bar around `Hh`, lifting lightness with a power curve (`HEADER_SOLID_L_EXP`)
//!      and tempering chroma (`HEADER_SOLID_CHROMA_GAIN`, gamut-clipped at constant `(L, H)`).
//! 2. **Left gauge mosaic (`CHROMATIC_BG_CHROMA_MIN`, `CHROMATIC_BG_LIGHTNESS_MIN`):**
//!    - When `Cb >= CHROMATIC_BG_CHROMA_MIN && Lb >= CHROMATIC_BG_LIGHTNESS_MIN` (fitted to the
//!      filmed orange full-colour theme), the left gauge pane takes a vivid mosaic gradient around
//!      `Hb` (`LEFT_CHROMATIC_*`) clamped below `0.65` lightness so white speed and gear digits
//!      stay legible, while the right pane and footer stay neutral dark charcoal.
//!    - Otherwise (fitted to the filmed blue, red, and brown dark-canvas themes), both panes use
//!      the dark mosaic lightness ramp (`LEFT_DARK_STOP_L`, `NIGHT_STOP_L`, `BRICK_LIGHTNESS`).
//! 3. **Ambient tint on dark surfaces (`DARK_TINT_*`, `cool_shadow_hue`):**
//!    - Strongly chromatic solid-header themes on dark canvases (`Ch > DARK_TINT_CHROMA_FLOOR`,
//!      fitted to the filmed blue theme vs. neutral dark canvases in red, brown, and orange's right
//!      pane) carry a capped cool-shadow tint (`<= DARK_TINT_CHROMA_MAX`) into dark mosaic
//!      surfaces, bricks, tiled overlays, diagonal hatches, minimal halo, `personal-background`,
//!      and footer, rotating the shadow hue smoothly toward OKLCH deep indigo via
//!      [`cool_shadow_hue`] so cyan headers keep navy-indigo dark panes instead of shifting green
//!      into petrol-teal. All other themes keep `c_dark = 0` (true neutral grey).
//! 4. **Selection highlight (`SELECTION_*`) and pre-start canvas (`PRE_CANVAS_*`):**
//!    - The MODE drawer selection highlight lifts `La` toward `SELECTION_L_MAX` while
//!      [`gamut_capped_selection_lightness`] keeps saturated low-cusp accents (such as crimson)
//!      from washing out into pastel pink and caps high-luminance unfilmed accents (such as yellow)
//!      so white drawer labels remain legible.
//!    - The pre-start and welcome-logo backdrop (`pre-background[0]`) scales continuously with
//!      `c_dark` from mid-dark charcoal (neutral themes) up to the luminous periwinkle-slate
//!      backdrop measured in the filmed blue car (`PRE_CANVAS_*`).
//!    - Driving-assist roads, lane markings, cars, dividers, and warning lamps stay strictly
//!      theme-invariant. CAN turn-by-turn guidance accents (`GUIDANCE_*`) and dark/neutral-theme
//!      `pre-background` are **inferred** from the same perceptual model.
//!
//! When no local firmware package is available (e.g. `--vnc` attach mode), [`ClusterPalette::builtin`]
//! keeps the cockpit artwork's own colours untouched (`Cow::Borrowed`) and uses the artwork's
//! built-in brick and guidance colours directly.

mod oklch;

use std::borrow::Cow;

use eframe::egui::{Color32, pos2};
pub use nac_image::theme::{ThemeColors, ThemeTable};

use oklch::{cap_lightness_for_chroma, oklch_to_rgb, rgb_to_oklch};

use super::art::geometry::{Path as ArtPath, Segment};
use super::art::{Color, Gradient, PERSONAL_BACKGROUND, Paint, Shape, Stroke};
use super::motion::HeaderBrickShade;
use super::motion::timing::BRICK_COLORS;

/// Mid-stop sky-cyan of `pre-background[1]` (`assets/cockpit/pre-start.json`) for the built-in
/// header brick wipe.
const BUILTIN_HEADER_MID: [u8; 3] = [0x39, 0xc8, 0xfc];

// ---------------------------------------------------------------------------
// Built-in fallback guidance colours lifted from `assets/cockpit/cockpit.json`
// ---------------------------------------------------------------------------

const BUILTIN_GUIDANCE_BG: Color32 = Color32::from_rgb(0x0c, 0x1b, 0x36);
const BUILTIN_GUIDANCE_ACCENT: Color32 = Color32::from_rgb(0x83, 0xec, 0xff);
const BUILTIN_GUIDANCE_ACCENT_DIM: Color32 = Color32::from_rgba_premultiplied(45, 92, 110, 120);
const BUILTIN_GUIDANCE_DIVIDER: Color32 = Color32::from_rgba_premultiplied(45, 108, 130, 110);

// ---------------------------------------------------------------------------
// Car-frame calibrated palette constants (one cohesive provenance block)
//
// Every tuned constant below is grouped by visual surface family, with
// provenance naming the measured real-car video value it reproduces (or
// `(inferred)` where extrapolated to unfilmed themes).
// ---------------------------------------------------------------------------

// --- Mode classification & cool-shadow dark-surface tint ---

/// Header lightness below this threshold selects dark charcoal + opaque accent stripe (filmed Red).
const DARK_HEADER_LIGHTNESS_MAX: f32 = 0.12;
/// Minimum touchscreen backdrop chroma to colour the left gauge mosaic (filmed Orange `C=0.14`).
const CHROMATIC_BG_CHROMA_MIN: f32 = 0.04;
/// Minimum touchscreen backdrop lightness to colour the left gauge mosaic (filmed Orange `L=0.46`).
const CHROMATIC_BG_LIGHTNESS_MIN: f32 = 0.20;
/// Minimum solid-header chroma before tinting dark panes (Blue `C=0.099` tinted; Brown `0.034` neutral).
const DARK_TINT_CHROMA_FLOOR: f32 = 0.045;
/// Dark-canvas chroma slope above `DARK_TINT_CHROMA_FLOOR`: reaches cap on Blue, zero on Brown.
const DARK_TINT_CHROMA_SLOPE: f32 = 1.05;
/// Dark-canvas chroma ceiling: reproduces filmed Blue dark-pane mosaic (`C ≈ 0.055–0.066`).
const DARK_TINT_CHROMA_MAX: f32 = 0.056;
/// Shadow-hue rotation pole (deg): matches filmed Blue navy-indigo canvases (`H ≈ 258–268°`).
const DARK_SHADOW_POLE_DEG: f32 = 266.0;
/// Maximum shadow-hue pull (deg, < 1 rad): rotates Blue 220° cyan to 259.6° navy (`cl-left` 260°).
const DARK_SHADOW_SHIFT_MAX_DEG: f32 = 55.0;

// --- Solid & dark top header bar (`cl-header-art`, `pre-background[1..3]`) ---

/// Solid-header lift exponent: maps Blue to pale ice-cyan `L=0.80`, Orange to `0.75`, Brown to `0.63`.
const HEADER_SOLID_L_EXP: f32 = 0.38;
/// Solid-header lower lightness floor: keeps darker unfilmed solid headers readable under white text (inferred).
const HEADER_SOLID_L_MIN: f32 = 0.50;
/// Solid-header upper lightness cap: keeps filmed cyan/teal bars luminous (`L ≈ 0.80–0.83`) under white text.
const HEADER_SOLID_L_MAX: f32 = 0.83;
/// Solid-header chroma scale: tempers cyan into filmed Blue's pale ice-cyan (`C ≈ 0.080–0.084`).
const HEADER_SOLID_CHROMA_GAIN: f32 = 0.82;
/// Solid-header 4-stop horizontal lightness contour matching `cl-header-art[0]` without dark mid-dip.
const HEADER_SOLID_STOP_DL: [f32; 4] = [-0.010, -0.032, 0.006, 0.022];
/// Solid-header 4-stop chroma weights: eases right-end chroma (`0.92`) on the brightest stop so pale cyan stays even.
const HEADER_SOLID_STOP_C_SCALE: [f32; 4] = [1.00, 1.05, 1.00, 0.92];
/// Solid-header top highlight hairline lightness lift above `l_bar` (matches `cockpit.json` `cl-header-art[1]`).
const HEADER_SOLID_TOP_EDGE_DL: f32 = 0.14;
/// Solid-header top hairline lightness cap: keeps top lip luminous without clipping to flat white (`cl-header-art[1]`).
const HEADER_SOLID_TOP_EDGE_L_MAX: f32 = 0.95;
/// Solid-header top hairline chroma attenuation: desaturates upper specular lip (`cl-header-art[1]`).
const HEADER_SOLID_TOP_EDGE_C_SCALE: f32 = 0.55;
/// Solid-header top hairline opacity: preserves subtle top-edge sheen (`cl-header-art[1]`).
const HEADER_SOLID_TOP_EDGE_ALPHA: f32 = 0.60;
/// Solid-header bottom hairline lightness lift above `l_bar`: reproduces bright ice-cyan lower lip on filmed Blue.
const HEADER_SOLID_BOTTOM_EDGE_DL: f32 = 0.16;
/// Solid-header bottom hairline lightness cap: reproduces crisp white-cyan lower lip on filmed Blue top bar.
const HEADER_SOLID_BOTTOM_EDGE_L_MAX: f32 = 0.98;
/// Solid-header bottom hairline chroma attenuation: desaturates bright lower border into pale white-cyan.
const HEADER_SOLID_BOTTOM_EDGE_C_SCALE: f32 = 0.50;
/// Solid-header bottom hairline opacity: reproduces visible bright bottom border on filmed solid headers.
const HEADER_SOLID_BOTTOM_EDGE_ALPHA: f32 = 0.75;

/// Dark-header charcoal stops and opaque bottom accent stripe (fitted to filmed Red theme).
const HEADER_DARK_STOP_L: [f32; 4] = [0.17, 0.15, 0.18, 0.20];
const HEADER_DARK_STOP_CHROMA: f32 = 0.003;
const HEADER_DARK_TOP_EDGE_L: f32 = 0.32;
const HEADER_DARK_TOP_EDGE_CHROMA: f32 = 0.004;
const HEADER_DARK_TOP_EDGE_ALPHA: f32 = 0.35;
const HEADER_DARK_STRIPE_L_EXP: f32 = 0.65;
const HEADER_DARK_STRIPE_L_MIN: f32 = 0.54;
const HEADER_DARK_STRIPE_L_MAX: f32 = 0.94;
const HEADER_DARK_STRIPE_CHROMA_GAIN: f32 = 1.15;
/// Scene-unit height of the opaque bottom accent stripe on dark-header themes (`~2 px`; filmed Red).
const DARK_HEADER_STRIPE_HEIGHT: f32 = 3.5;

// --- Left gauge mosaic, dark panes, pre-start canvas, footer & bricks ---

/// Chromatic left gauge mosaic parameters (fitted to filmed full-colour Orange theme).
const LEFT_CHROMATIC_L_EXP: f32 = 0.65;
const LEFT_CHROMATIC_L_MIN: f32 = 0.42;
const LEFT_CHROMATIC_L_MAX: f32 = 0.65;
const LEFT_CHROMATIC_CHROMA_GAIN: f32 = 1.15;
const LEFT_CHROMATIC_STOP_DL: [f32; 3] = [0.030, 0.0, -0.055];
const LEFT_CHROMATIC_STOP_C_SCALE: [f32; 3] = [1.00, 1.00, 1.05];
const LEFT_CHROMATIC_TILE_DL: f32 = 0.22;
const LEFT_CHROMATIC_TILE_L_MAX: f32 = 0.94;
const LEFT_CHROMATIC_TILE_C_SCALE: f32 = 0.65;

/// Dark left gauge mosaic, night pane, and footer lightness/chroma ramps (mirroring `cockpit.json`).
const LEFT_DARK_STOP_L: [f32; 3] = [0.17, 0.22, 0.28];
const LEFT_DARK_STOP_C_SCALE: [f32; 3] = [0.90, 1.05, 1.25];
/// Left-pane dark checkerboard overlay lightness: reproduces filmed left-pane brick contrast on Blue, Red, and Brown.
const LEFT_DARK_TILE_L: f32 = 0.86;
const LEFT_DARK_TILE_C_SCALE: f32 = 1.10;
const NIGHT_STOP_L: [f32; 3] = [0.185, 0.228, 0.285];
const NIGHT_STOP_C_SCALE: [f32; 3] = [0.95, 1.10, 1.25];
const FOOTER_STOP_L: [f32; 2] = [0.18, 0.15];
const FOOTER_STOP_C_SCALE: f32 = 0.70;

/// Pre-start canvas base lightness `[top, bottom]` for neutral themes (`c_dark = 0`): mid-dark charcoal (inferred).
const PRE_CANVAS_BASE_L: [f32; 2] = [0.24, 0.29];
/// Pre-start canvas lightness lift at full `DARK_TINT_CHROMA_MAX`: lifts Blue to `L=0.49..0.54` (matches filmed `f_00m20s` after exposure normalisation).
const PRE_CANVAS_TINT_L_BOOST: f32 = 0.25;
/// Pre-start canvas chroma scale `[top, bottom]` relative to `c_dark`: yields periwinkle `C ≈ 0.098..0.104` (filmed `C ≈ 0.107`).
const PRE_CANVAS_C_SCALE: [f32; 2] = [1.75, 1.85];

/// Original 8-step OKLCH lightness values of `brick-0..7` in `cluster-motion.json`, kept separate
/// from [`BRICK_LIGHTNESS`] so [`nearest_brick_index`] maps artwork fills 1:1 onto indices `0..8`.
const ARTWORK_BRICK_LIGHTNESS: [f32; BRICK_COLORS] =
    [0.190, 0.219, 0.240, 0.264, 0.300, 0.349, 0.388, 0.449];
/// Derived 8-step brick lightness ramp (`b0..b7`): composited at [`TEXTURE_BRICK_ALPHA`] over `pane-night` (`dark-texture` uses `b0..b6`), matches filmed Minimal OKLab L spread (`p1–p99 = 0.321`).
const BRICK_LIGHTNESS: [f32; BRICK_COLORS] =
    [0.195, 0.245, 0.300, 0.360, 0.425, 0.495, 0.570, 0.630];
/// Opacity of `dark-texture` mosaic tiles over `pane-night`: replaces `cluster-motion.json`'s 54% alpha so composited Minimal tiles hit filmed `p1–p99 = 0.321` while keeping subtle vertical gradient bleed (`assist-texture` keeps its artist-authored `0.10–0.32` per-tile alpha).
const TEXTURE_BRICK_ALPHA: f32 = 0.88;
/// Brick chroma base scale at `brick-0`: matches filmed dark navy tile chroma (`C ≈ 0.048`).
const BRICK_CHROMA_MIN_SCALE: f32 = 0.85;
/// Brick chroma linear span to `brick-7`: yields composited `brick-6` chroma `C ≈ 0.082` (filmed Minimal `f_01m31s` WB `0.074`).
const BRICK_CHROMA_SPAN_SCALE: f32 = 0.80;

// --- MODE drawer selection highlight (`selection`) ---

/// Selection-bar lift exponent: lifts mid-luminance accents (Blue, Orange, Brown) toward `SELECTION_L_MAX`.
const SELECTION_L_EXP: f32 = 0.31;
/// Selection-bar lower lightness floor: keeps very dark unfilmed accents distinct over dark drawer bricks (inferred).
const SELECTION_L_MIN: f32 = 0.54;
/// Selection-bar upper lightness cap: puts Blue peak (`0.81 + 0.025 = 0.835`) `ΔL ≈ +0.03–0.04` above header (filmed `+0.042`) while keeping white text legible (`L <= 0.84`) on unfilmed yellow.
const SELECTION_L_MAX: f32 = 0.81;
/// Upper-ceiling chroma margin when lifting `L > La`: stops crimson (`C=0.20`) near its sRGB cusp (`L=0.67`) while cyan reaches `0.81`.
const SELECTION_GAMUT_CHROMA_RATIO: f32 = 1.18;
/// Selection-bar 3-stop vertical lightness contour matching `cluster-motion.json` `cl-sky`.
const SELECTION_STOP_DL: [f32; 3] = [-0.030, 0.025, -0.005];
/// Selection-bar 3-stop chroma weights: eases peak bar chroma (`0.92`) toward filmed Blue's pale ice-cyan highlight (`f_01m15s`) while preserving vivid crimson/ruby on Red themes.
const SELECTION_STOP_C_SCALE: [f32; 3] = [1.00, 0.92, 1.00];
/// Selection-bar top hairline lightness lift above `l_sel` (matches `cluster-motion.json` `selection[1]`).
const SELECTION_EDGE_DL: f32 = 0.14;
/// Selection-bar top hairline lightness cap: keeps bright upper lip below pure clipping (`selection[1]`).
const SELECTION_EDGE_L_MAX: f32 = 0.95;
/// Selection-bar top hairline chroma attenuation: desaturates bright top lip into crisp ice highlight (`selection[1]`).
const SELECTION_EDGE_C_SCALE: f32 = 0.60;

// --- Personal backdrop, tiled overlays, minimal halo, diagonal hatches & CAN guidance ---

/// Surface chroma gain for `personal-background`, `assist-texture`, `minimal-halo`, and `tile-hatch`: `C=0.101` on Blue, `0` on neutral themes.
const SURFACE_CHROMA_GAIN: f32 = 1.80;

/// Host-rendered CAN guidance pane colours (inferred from the dark canvas & accent hue).
const GUIDANCE_BG_L: f32 = 0.19;
const GUIDANCE_BG_C_SCALE: f32 = 0.90;
const GUIDANCE_ACCENT_L_EXP: f32 = 0.50;
const GUIDANCE_ACCENT_L_MIN: f32 = 0.65;
const GUIDANCE_ACCENT_L_MAX: f32 = 0.88;
const GUIDANCE_ACCENT_CHROMA_GAIN: f32 = 1.15;
const GUIDANCE_ACCENT_DIM_ALPHA: u8 = 120;
const GUIDANCE_DIVIDER_ALPHA: u8 = 110;

/// Returns whether `layer_id` is modified by [`ClusterPalette::recolor_shape`] (used to evict only
/// themed cluster sprites when switching themes while keeping tell-tales, lamps, dividers, roads,
/// graduations, and static plates cached).
pub(super) fn is_themed_layer(layer_id: &str) -> bool {
    PERSONAL_BACKGROUND.contains(&layer_id)
        || matches!(
            layer_id,
            "cl-header-art"
                | "cl-fixed-instruments"
                | "cl-status-strip"
                | "selection"
                | "dark-left"
                | "minimal-halo"
                | "left-tiles"
                | "left-hatch"
                | "tile-hatch"
                | "pane-night"
                | "dark-texture"
                | "assist-texture"
                | "anzeigen-tiles"
                | "pre-background"
        )
}

/// Full instrument-cluster colour palette: either [`ClusterPalette::builtin`] (embedded artwork
/// colours unchanged) or [`ClusterPalette::derive`] (computed from a theme's three touchscreen
/// colours).
#[derive(Clone, Debug, PartialEq)]
pub struct ClusterPalette {
    /// Eight-step mosaic brick shades (`brick-0` through `brick-7`) for right-pane textures,
    /// MODE drawer, and mosaic wipe transitions.
    pub(super) bricks: [Color32; BRICK_COLORS],
    /// Four-step mosaic shades (`Slate`, `Mid`, `Bright`, `Highlight`) for the pre-start header
    /// brick wipe, derived in OKLCH from the active theme's header bar and dark mosaic.
    header_bricks: [Color32; 4],
    /// Colours for the host-rendered CAN turn-by-turn guidance pane (`cluster/guidance.rs`).
    pub(super) guidance_bg: Color32,
    pub(super) guidance_accent: Color32,
    pub(super) guidance_accent_dim: Color32,
    pub(super) guidance_divider: Color32,
    /// Layer recolouring parameters (`None` for the built-in artwork palette, which keeps every
    /// vector shape `Cow::Borrowed` untouched).
    recolor: Option<RecolorSpec>,
}

/// Hue and upper chroma cap for continuously recolouring translucent overlays, halos, and
/// stroked hatches without altering their artwork lightness or opacity.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SurfaceTint {
    max_chroma: f32,
    hue: f32,
}

impl SurfaceTint {
    fn rgb(self, rgb: [u8; 3]) -> [u8; 3] {
        let (l, chroma, _) = rgb_to_oklch(rgb);
        oklch_to_rgb(l, chroma.min(self.max_chroma), self.hue)
    }

    fn solid_fill<'a>(self, shape: &'a Shape) -> Cow<'a, Shape> {
        let Some(Paint::Solid(orig)) = shape.fill else {
            return Cow::Borrowed(shape);
        };
        map_solid_fill(shape, self.rgb(orig.rgb), None)
    }

    fn solid_stroke<'a>(self, shape: &'a Shape) -> Cow<'a, Shape> {
        let Some(stroke) = &shape.stroke else {
            return Cow::Borrowed(shape);
        };
        let Paint::Solid(orig) = stroke.paint else {
            return Cow::Borrowed(shape);
        };
        Cow::Owned(Shape {
            path: shape.path.clone(),
            rule: shape.rule,
            fill: shape.fill.clone(),
            stroke: Some(Stroke {
                paint: Paint::Solid(Color { rgb: self.rgb(orig.rgb), alpha: orig.alpha }),
                ..stroke.clone()
            }),
        })
    }

    fn gradient_fill<'a>(self, shape: &'a Shape) -> Cow<'a, Shape> {
        let Some(Paint::Gradient(grad)) = &shape.fill else {
            return Cow::Borrowed(shape);
        };
        let stops = grad
            .stops
            .iter()
            .map(|&(offset, orig)| (offset, Color { rgb: self.rgb(orig.rgb), alpha: orig.alpha }))
            .collect();
        Cow::Owned(Shape {
            path: shape.path.clone(),
            rule: shape.rule,
            fill: Some(Paint::Gradient(Gradient { stops, ..grad.clone() })),
            stroke: shape.stroke.clone(),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
struct RecolorSpec {
    dark_header: bool,
    header_stops: [[u8; 3]; 4],
    header_top_edge: [u8; 3],
    header_top_alpha: f32,
    header_bottom_stripe: [u8; 3],
    header_bottom_alpha: f32,
    left_stops: [[u8; 3]; 3],
    left_tile: [u8; 3],
    left_tint: SurfaceTint,
    night_stops: [[u8; 3]; 3],
    pre_canvas_stops: [[u8; 3]; 2],
    footer_stops: [[u8; 3]; 2],
    selection_stops: [[u8; 3]; 3],
    selection_edge: [u8; 3],
    dark_tint: SurfaceTint,
}

impl ClusterPalette {
    /// Built-in cockpit artwork palette used when no local firmware theme table is available
    /// (e.g. attach mode or before a firmware boots). Leaves every vector layer untouched.
    pub fn builtin(brick_colors: &[Color32; BRICK_COLORS]) -> Self {
        Self {
            bricks: *brick_colors,
            header_bricks: derive_solid_header_bricks(BUILTIN_HEADER_MID, brick_colors[6]),
            guidance_bg: BUILTIN_GUIDANCE_BG,
            guidance_accent: BUILTIN_GUIDANCE_ACCENT,
            guidance_accent_dim: BUILTIN_GUIDANCE_ACCENT_DIM,
            guidance_divider: BUILTIN_GUIDANCE_DIVIDER,
            recolor: None,
        }
    }

    /// Derives a complete cluster palette from any theme's three defining touchscreen colours.
    pub fn derive(colors: ThemeColors) -> Self {
        let (lh, ch, hh) = rgb_to_oklch(colors.header_fill);
        let (la, ca, ha) = rgb_to_oklch(colors.accent);
        let (lb, cb, hb) = rgb_to_oklch(colors.background);

        let dark_header = lh < DARK_HEADER_LIGHTNESS_MAX;
        let chromatic_background =
            cb >= CHROMATIC_BG_CHROMA_MIN && lb >= CHROMATIC_BG_LIGHTNESS_MIN;

        let (c_dark, h_dark) =
            if !dark_header && !chromatic_background && ch > DARK_TINT_CHROMA_FLOOR {
                (
                    ((ch - DARK_TINT_CHROMA_FLOOR) * DARK_TINT_CHROMA_SLOPE)
                        .min(DARK_TINT_CHROMA_MAX),
                    cool_shadow_hue(hh),
                )
            } else {
                (0.0, 0.0)
            };

        let (
            header_stops,
            header_top_edge,
            header_top_alpha,
            header_bottom_stripe,
            header_bottom_alpha,
        ) = if !dark_header {
            let l_bar = lh.powf(HEADER_SOLID_L_EXP).clamp(HEADER_SOLID_L_MIN, HEADER_SOLID_L_MAX);
            let c_bar = ch * HEADER_SOLID_CHROMA_GAIN;
            let stops = std::array::from_fn(|i| {
                oklch_to_rgb(
                    l_bar + HEADER_SOLID_STOP_DL[i],
                    c_bar * HEADER_SOLID_STOP_C_SCALE[i],
                    hh,
                )
            });
            (
                stops,
                oklch_to_rgb(
                    (l_bar + HEADER_SOLID_TOP_EDGE_DL).min(HEADER_SOLID_TOP_EDGE_L_MAX),
                    c_bar * HEADER_SOLID_TOP_EDGE_C_SCALE,
                    hh,
                ),
                HEADER_SOLID_TOP_EDGE_ALPHA,
                oklch_to_rgb(
                    (l_bar + HEADER_SOLID_BOTTOM_EDGE_DL).min(HEADER_SOLID_BOTTOM_EDGE_L_MAX),
                    c_bar * HEADER_SOLID_BOTTOM_EDGE_C_SCALE,
                    hh,
                ),
                HEADER_SOLID_BOTTOM_EDGE_ALPHA,
            )
        } else {
            let l_stripe = la
                .powf(HEADER_DARK_STRIPE_L_EXP)
                .clamp(HEADER_DARK_STRIPE_L_MIN, HEADER_DARK_STRIPE_L_MAX);
            let c_stripe = ca * HEADER_DARK_STRIPE_CHROMA_GAIN;
            let stops = std::array::from_fn(|i| {
                oklch_to_rgb(HEADER_DARK_STOP_L[i], HEADER_DARK_STOP_CHROMA, ha)
            });
            (
                stops,
                oklch_to_rgb(HEADER_DARK_TOP_EDGE_L, HEADER_DARK_TOP_EDGE_CHROMA, ha),
                HEADER_DARK_TOP_EDGE_ALPHA,
                oklch_to_rgb(l_stripe, c_stripe, ha),
                1.0,
            )
        };

        let dark_tint = SurfaceTint { max_chroma: c_dark * SURFACE_CHROMA_GAIN, hue: h_dark };
        let (left_stops, left_tile, left_tint) = if chromatic_background {
            let l_left =
                lb.powf(LEFT_CHROMATIC_L_EXP).clamp(LEFT_CHROMATIC_L_MIN, LEFT_CHROMATIC_L_MAX);
            let c_left = cb * LEFT_CHROMATIC_CHROMA_GAIN;
            let stops = std::array::from_fn(|i| {
                oklch_to_rgb(
                    l_left + LEFT_CHROMATIC_STOP_DL[i],
                    c_left * LEFT_CHROMATIC_STOP_C_SCALE[i],
                    hb,
                )
            });
            let tile_c = c_left * LEFT_CHROMATIC_TILE_C_SCALE;
            (
                stops,
                oklch_to_rgb(
                    (l_left + LEFT_CHROMATIC_TILE_DL).min(LEFT_CHROMATIC_TILE_L_MAX),
                    tile_c,
                    hb,
                ),
                SurfaceTint { max_chroma: tile_c, hue: hb },
            )
        } else {
            let stops = std::array::from_fn(|i| {
                oklch_to_rgb(LEFT_DARK_STOP_L[i], c_dark * LEFT_DARK_STOP_C_SCALE[i], h_dark)
            });
            (
                stops,
                oklch_to_rgb(LEFT_DARK_TILE_L, c_dark * LEFT_DARK_TILE_C_SCALE, h_dark),
                dark_tint,
            )
        };

        let bricks = std::array::from_fn(|i| {
            let frac = i as f32 / (BRICK_COLORS - 1) as f32;
            let c = c_dark * (BRICK_CHROMA_MIN_SCALE + BRICK_CHROMA_SPAN_SCALE * frac);
            rgb_color32(oklch_to_rgb(BRICK_LIGHTNESS[i], c, h_dark))
        });

        let night_stops = std::array::from_fn(|i| {
            oklch_to_rgb(NIGHT_STOP_L[i], c_dark * NIGHT_STOP_C_SCALE[i], h_dark)
        });

        let pre_boost = (c_dark / DARK_TINT_CHROMA_MAX) * PRE_CANVAS_TINT_L_BOOST;
        let pre_canvas_stops = std::array::from_fn(|i| {
            oklch_to_rgb(PRE_CANVAS_BASE_L[i] + pre_boost, c_dark * PRE_CANVAS_C_SCALE[i], h_dark)
        });

        let footer_stops = std::array::from_fn(|i| {
            oklch_to_rgb(FOOTER_STOP_L[i], c_dark * FOOTER_STOP_C_SCALE, h_dark)
        });

        let l_sel = gamut_capped_selection_lightness(la, ca, ha);
        let selection_stops = std::array::from_fn(|i| {
            oklch_to_rgb(l_sel + SELECTION_STOP_DL[i], ca * SELECTION_STOP_C_SCALE[i], ha)
        });
        let selection_edge = oklch_to_rgb(
            (l_sel + SELECTION_EDGE_DL).min(SELECTION_EDGE_L_MAX),
            ca * SELECTION_EDGE_C_SCALE,
            ha,
        );

        let guidance_bg =
            rgb_color32(oklch_to_rgb(GUIDANCE_BG_L, c_dark * GUIDANCE_BG_C_SCALE, h_dark));
        let acc_rgb = oklch_to_rgb(
            la.powf(GUIDANCE_ACCENT_L_EXP).clamp(GUIDANCE_ACCENT_L_MIN, GUIDANCE_ACCENT_L_MAX),
            ca * GUIDANCE_ACCENT_CHROMA_GAIN,
            ha,
        );
        let guidance_accent = rgb_color32(acc_rgb);
        let guidance_accent_dim = premultiplied(acc_rgb, GUIDANCE_ACCENT_DIM_ALPHA);
        let guidance_divider = premultiplied(acc_rgb, GUIDANCE_DIVIDER_ALPHA);

        let header_bricks = if dark_header {
            derive_dark_header_bricks(ha)
        } else {
            derive_solid_header_bricks(header_stops[1], bricks[6])
        };

        Self {
            bricks,
            header_bricks,
            guidance_bg,
            guidance_accent,
            guidance_accent_dim,
            guidance_divider,
            recolor: Some(RecolorSpec {
                dark_header,
                header_stops,
                header_top_edge,
                header_top_alpha,
                header_bottom_stripe,
                header_bottom_alpha,
                left_stops,
                left_tile,
                left_tint,
                night_stops,
                pre_canvas_stops,
                footer_stops,
                selection_stops,
                selection_edge,
                dark_tint,
            }),
        }
    }

    /// Returns the active theme's OKLCH-derived mosaic brick colour for the pre-start header wipe.
    pub(super) fn header_brick(&self, shade: HeaderBrickShade) -> Color32 {
        self.header_bricks[shade as usize]
    }

    /// Recolours one artwork shape belonging to `layer_id` at index `shape_idx`, returning
    /// `Cow::Borrowed` untouched for the built-in palette and for every theme-invariant layer
    /// (tell-tales, warning lamps, live digits, graduations, fuel gauge, seating badge,
    /// speed-limit sign).
    pub(super) fn recolor_shape<'a>(
        &self,
        layer_id: &str,
        shape_idx: usize,
        shape: &'a Shape,
    ) -> Cow<'a, Shape> {
        let Some(spec) = &self.recolor else {
            return Cow::Borrowed(shape);
        };
        match (layer_id, shape_idx) {
            ("cl-header-art", 0) => map_fill_stops(shape, &spec.header_stops),
            ("cl-header-art", 1) => {
                map_solid_fill(shape, spec.header_top_edge, Some(spec.header_top_alpha))
            }
            ("cl-header-art" | "pre-background", 2) => spec.recolor_header_bottom_stripe(shape),
            ("cl-fixed-instruments", 0) => map_fill_stops(shape, &spec.left_stops),
            ("cl-fixed-instruments", _) | ("left-tiles", _) => {
                map_solid_fill(shape, spec.left_tile, None)
            }
            ("cl-status-strip", 0) => map_fill_stops(shape, &spec.footer_stops),
            ("selection", 0) => map_fill_stops(shape, &spec.selection_stops),
            ("selection", 1) => map_solid_fill(shape, spec.selection_edge, None),
            ("dark-left" | "pane-night", 0) => map_fill_stops(shape, &spec.night_stops),
            ("minimal-halo", 0) => spec.dark_tint.gradient_fill(shape),
            (layer, _)
                if PERSONAL_BACKGROUND.contains(&layer)
                    || matches!(layer, "assist-texture" | "anzeigen-tiles") =>
            {
                spec.dark_tint.solid_fill(shape)
            }
            ("left-hatch", _) => spec.left_tint.solid_stroke(shape),
            ("tile-hatch", _) => spec.dark_tint.solid_stroke(shape),
            ("dark-texture", _) => {
                let Some(Paint::Solid(c)) = shape.fill else {
                    return Cow::Borrowed(shape);
                };
                let (l, _, _) = rgb_to_oklch(c.rgb);
                let brick = self.bricks[nearest_brick_index(l)];
                map_solid_fill(shape, [brick.r(), brick.g(), brick.b()], Some(TEXTURE_BRICK_ALPHA))
            }
            ("pre-background", 0) => map_fill_stops(shape, &spec.pre_canvas_stops),
            ("pre-background", 1) => map_fill_stops(
                shape,
                &[spec.header_stops[0], spec.header_stops[1], spec.header_stops[3]],
            ),
            _ => Cow::Borrowed(shape),
        }
    }
}

impl RecolorSpec {
    /// Recolours the header's bottom hairline (`cl-header-art[2]` / `pre-background[2]`), widening
    /// it upward to [`DARK_HEADER_STRIPE_HEIGHT`] on dark-header themes so the opaque accent stripe
    /// is baked directly into the cached sprite with no separate overlay pass.
    fn recolor_header_bottom_stripe<'a>(&self, shape: &'a Shape) -> Cow<'a, Shape> {
        if !self.dark_header {
            return map_solid_fill(
                shape,
                self.header_bottom_stripe,
                Some(self.header_bottom_alpha),
            );
        }
        let b = shape.path.bounds();
        let top = (b.max.y - DARK_HEADER_STRIPE_HEIGHT).min(b.min.y);
        let path = ArtPath {
            segments: vec![
                Segment::MoveTo(pos2(b.min.x, top)),
                Segment::LineTo(pos2(b.max.x, top)),
                Segment::LineTo(pos2(b.max.x, b.max.y)),
                Segment::LineTo(pos2(b.min.x, b.max.y)),
                Segment::Close,
            ],
        };
        Cow::Owned(Shape {
            path,
            rule: shape.rule,
            fill: Some(Paint::Solid(Color {
                rgb: self.header_bottom_stripe,
                alpha: self.header_bottom_alpha,
            })),
            stroke: None,
        })
    }
}

fn map_solid_fill<'a>(shape: &'a Shape, rgb: [u8; 3], alpha: Option<f32>) -> Cow<'a, Shape> {
    let Some(Paint::Solid(orig)) = shape.fill else {
        return Cow::Borrowed(shape);
    };
    let next = Color { rgb, alpha: alpha.unwrap_or(orig.alpha) };
    Cow::Owned(Shape {
        path: shape.path.clone(),
        rule: shape.rule,
        fill: Some(Paint::Solid(next)),
        stroke: shape.stroke.clone(),
    })
}

fn map_fill_stops<'a>(shape: &'a Shape, target: &[[u8; 3]]) -> Cow<'a, Shape> {
    let Some(Paint::Gradient(grad)) = &shape.fill else {
        return Cow::Borrowed(shape);
    };
    if grad.stops.is_empty() || target.is_empty() {
        return Cow::Borrowed(shape);
    }
    let stops = grad
        .stops
        .iter()
        .enumerate()
        .map(|(i, &(offset, orig))| {
            let rgb = target[i.min(target.len() - 1)];
            (offset, Color { rgb, alpha: orig.alpha })
        })
        .collect();
    Cow::Owned(Shape {
        path: shape.path.clone(),
        rule: shape.rule,
        fill: Some(Paint::Gradient(Gradient { stops, ..grad.clone() })),
        stroke: shape.stroke.clone(),
    })
}

/// Pulls chromatic solid-header hues smoothly toward the cool navy-indigo shadow pole
/// (`DARK_SHADOW_POLE_DEG`) measured on the real car's dark cluster surfaces, so cyan headers
/// produce navy-indigo dark panes instead of shifting green into petrol-teal. Because
/// `DARK_SHADOW_SHIFT_MAX_DEG < 1 rad`, the mapping is smooth (`C^∞`), periodic, and strictly
/// monotonic around the entire hue circle with fixed points at `266°` and `86°`.
fn cool_shadow_hue(header_hue_deg: f32) -> f32 {
    let pull = (DARK_SHADOW_POLE_DEG - header_hue_deg).to_radians().sin();
    (header_hue_deg + DARK_SHADOW_SHIFT_MAX_DEG * pull).rem_euclid(360.0)
}

/// Lifts a MODE-drawer selection accent's lightness toward [`SELECTION_L_MAX`] while refusing to
/// push saturated low-cusp hues (such as crimson) past their upper sRGB ceiling into washed-out
/// pastels.
fn gamut_capped_selection_lightness(la: f32, ca: f32, ha: f32) -> f32 {
    let target = la.powf(SELECTION_L_EXP).clamp(SELECTION_L_MIN, SELECTION_L_MAX);
    cap_lightness_for_chroma(la, target, ca * SELECTION_GAMUT_CHROMA_RATIO, ha).max(SELECTION_L_MIN)
}

fn nearest_brick_index(lightness: f32) -> usize {
    ARTWORK_BRICK_LIGHTNESS
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (lightness - **a).abs().total_cmp(&(lightness - **b).abs()))
        .map_or(0, |(idx, _)| idx)
}

fn rgb_color32([r, g, b]: [u8; 3]) -> Color32 {
    Color32::from_rgb(r, g, b)
}

fn premultiplied([r, g, b]: [u8; 3], alpha: u8) -> Color32 {
    let scale = |ch: u8| ((u16::from(ch) * u16::from(alpha) + 127) / 255) as u8;
    Color32::from_rgba_premultiplied(scale(r), scale(g), scale(b), alpha)
}

/// Derives the four strictly increasing lightness shades (`Slate`, `Mid`, `Bright`, `Highlight`)
/// for the pre-start header brick wipe on dark-header themes (charcoal/silver/white tinted
/// subtly by the accent hue `ha`).
fn derive_dark_header_bricks(ha: f32) -> [Color32; 4] {
    [
        rgb_color32(oklch_to_rgb(0.24, 0.005, ha)),
        rgb_color32(oklch_to_rgb(0.38, 0.012, ha)),
        rgb_color32(oklch_to_rgb(0.58, 0.018, ha)),
        rgb_color32(oklch_to_rgb(0.95, 0.025, ha)),
    ]
}

/// Derives the four strictly increasing lightness shades (`Slate`, `Mid`, `Bright`, `Highlight`)
/// for the pre-start header brick wipe on solid-header themes directly in OKLCH.
fn derive_solid_header_bricks(header_mid: [u8; 3], slate_brick: Color32) -> [Color32; 4] {
    let (l_h, c_h, h_h) = rgb_to_oklch(header_mid);
    let (l_s, c_s, h_s) = rgb_to_oklch([slate_brick.r(), slate_brick.g(), slate_brick.b()]);
    let slate_hue = if c_s > 0.005 { h_s } else { h_h };
    [
        rgb_color32(oklch_to_rgb(l_s.clamp(0.40, 0.48), (c_s + c_h * 0.20).min(0.085), slate_hue)),
        rgb_color32(oklch_to_rgb((l_h + 0.03).clamp(0.56, 0.84), c_h * 1.05, h_h)),
        rgb_color32(oklch_to_rgb((l_h + 0.16).clamp(0.76, 0.92), c_h * 0.58, h_h)),
        rgb_color32(oklch_to_rgb(0.97, c_h * 0.18, h_h)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::art::{MotionRecipe, artwork};

    fn hue_delta(a: f32, b: f32) -> f32 {
        (a - b + 180.0).rem_euclid(360.0) - 180.0
    }

    #[test]
    fn builtin_palette_leaves_every_shape_borrowed_and_preserves_artwork_bricks() {
        let art = artwork();
        let builtin = ClusterPalette::builtin(&art.brick_colors);
        assert_eq!(builtin.bricks, art.brick_colors);
        for layer in ["cl-header-art", "cl-fixed-instruments", "selection", "pre-background"] {
            for (idx, shape) in art.layer(layer).iter().enumerate() {
                assert!(matches!(builtin.recolor_shape(layer, idx, shape), Cow::Borrowed(_)));
            }
        }
    }

    #[test]
    fn personal_recolours_all_three_fills_without_changing_path_opacity_or_instruments() {
        let art = artwork();
        let palette = ClusterPalette::derive(ThemeColors {
            header_fill: [24, 152, 92],
            accent: [24, 152, 92],
            background: [12; 3],
        });
        for id in PERSONAL_BACKGROUND {
            assert!(is_themed_layer(id));
            for (i, shape) in art.layer(id).iter().enumerate() {
                let themed = palette.recolor_shape(id, i, shape);
                let (Some(Paint::Solid(before)), Some(Paint::Solid(after))) =
                    (&shape.fill, &themed.fill)
                else {
                    panic!("expected a solid fill in {id}")
                };
                assert_eq!(before.alpha, after.alpha);
                assert_ne!(before.rgb, after.rgb);
            }
        }
        // Personal widgets stay unthemed via `SpriteKey::PersonalLayer`, and their non-colliding
        // IDs are never marked themed in `is_themed_layer`.
        for id in ["rpm-dial", "trip-badges", "temp-tracks"] {
            assert!(!is_themed_layer(id));
            assert!(matches!(
                palette.recolor_shape(id, 0, &art.personal_layer(id)[0]),
                Cow::Borrowed(_)
            ));
        }
    }

    #[test]
    fn artwork_paint_kinds_match_every_recolor_shape_index() {
        let art = artwork();
        let assert_grad = |layer: &str, idx: usize, min_stops: usize| {
            let shape = &art.layer(layer)[idx];
            match &shape.fill {
                Some(Paint::Gradient(g)) => assert!(
                    g.stops.len() >= min_stops,
                    "{layer}[{idx}] expected >= {min_stops} stops, got {}",
                    g.stops.len()
                ),
                other => panic!("{layer}[{idx}] expected Paint::Gradient, got {other:?}"),
            }
        };
        let assert_solid = |layer: &str, idx: usize| {
            let shape = &art.layer(layer)[idx];
            assert!(
                matches!(shape.fill, Some(Paint::Solid(_))),
                "{layer}[{idx}] expected Paint::Solid, got {:?}",
                shape.fill
            );
        };

        assert_grad("cl-header-art", 0, 4);
        assert_solid("cl-header-art", 1);
        assert_solid("cl-header-art", 2);
        assert_grad("cl-fixed-instruments", 0, 3);
        assert!(art.layer("cl-fixed-instruments").len() > 1);
        for i in 1..art.layer("cl-fixed-instruments").len() {
            assert_solid("cl-fixed-instruments", i);
        }
        assert_grad("cl-status-strip", 0, 2);
        assert_grad("selection", 0, 3);
        assert_solid("selection", 1);
        assert_grad("dark-left", 0, 3);
        assert_grad("minimal-halo", 0, 2);
        assert_grad("pane-night", 0, 3);
        for tex in ["left-tiles", "dark-texture", "assist-texture", "anzeigen-tiles"] {
            assert!(!art.layer(tex).is_empty());
            for i in 0..art.layer(tex).len() {
                assert_solid(tex, i);
            }
        }
        for hatch in ["left-hatch", "tile-hatch"] {
            assert!(!art.layer(hatch).is_empty());
            for (idx, shape) in art.layer(hatch).iter().enumerate() {
                assert!(
                    matches!(shape.stroke.as_ref().map(|s| &s.paint), Some(Paint::Solid(_))),
                    "{hatch}[{idx}] expected solid stroke, got {:?}",
                    shape.stroke
                );
            }
        }
        assert_grad("pre-background", 0, 2);
        assert_grad("pre-background", 1, 3);
        assert_solid("pre-background", 2);
        for layer in [
            "cl-header-art",
            "cl-fixed-instruments",
            "cl-status-strip",
            "selection",
            "dark-left",
            "minimal-halo",
            "left-tiles",
            "left-hatch",
            "tile-hatch",
            "pane-night",
            "dark-texture",
            "assist-texture",
            "pre-background",
        ] {
            assert!(is_themed_layer(layer), "{layer} must be marked themed");
        }
    }

    #[test]
    fn solid_header_and_chromatic_background_drive_cluster_modes_without_theme_ids() {
        let art = artwork();

        // Synthetic full-colour theme: solid violet header + emerald chromatic background.
        let full_colour = ClusterPalette::derive(ThemeColors {
            header_fill: [120, 40, 200],
            accent: [155, 65, 235],
            background: [28, 164, 82],
        });
        let spec = full_colour.recolor.as_ref().unwrap();
        assert!(!spec.dark_header);
        let (lh, _, hh) = rgb_to_oklch(spec.header_stops[2]);
        assert!(lh > 0.50 && hue_delta(hh, rgb_to_oklch([120, 40, 200]).2).abs() < 4.0);
        let (ll, cl, hl) = rgb_to_oklch(spec.left_stops[1]);
        assert!(ll > 0.50 && cl > 0.10 && hue_delta(hl, rgb_to_oklch([28, 164, 82]).2).abs() < 6.0);
        // Right pane bricks stay neutral dark charcoal even on a chromatic left canvas.
        let (_, cb, _) = rgb_to_oklch([
            full_colour.bricks[3].r(),
            full_colour.bricks[3].g(),
            full_colour.bricks[3].b(),
        ]);
        assert!(cb < 0.01, "expected neutral right bricks, got chroma {cb}");

        // Synthetic dark-header theme: black header + bright magenta accent + dark canvas.
        let dark_magenta = ClusterPalette::derive(ThemeColors {
            header_fill: [0, 0, 0],
            accent: [220, 32, 168],
            background: [12, 12, 12],
        });
        let spec = dark_magenta.recolor.as_ref().unwrap();
        assert!(spec.dark_header);
        assert_eq!(spec.header_bottom_alpha, 1.0);
        for layer in ["cl-header-art", "pre-background"] {
            let orig = &art.layer(layer)[2];
            let widened = dark_magenta.recolor_shape(layer, 2, orig);
            let b = widened.path.bounds();
            assert!((b.height() - DARK_HEADER_STRIPE_HEIGHT).abs() < 0.05);
            let Some(Paint::Solid(c)) = widened.fill else { panic!("expected solid stripe") };
            assert_eq!(c.alpha, 1.0);
            let (ls, cs, hs) = rgb_to_oklch(c.rgb);
            assert!(
                ls >= 0.54
                    && cs > 0.15
                    && hue_delta(hs, rgb_to_oklch([220, 32, 168]).2).abs() < 6.0
            );
        }
        assert!(rgb_to_oklch(spec.header_stops[1]).0 < 0.22);
        assert!(rgb_to_oklch(spec.left_stops[1]).1 < 0.01);

        // Synthetic high-luminance accent (bright lime) keeps selection bar legible under white text.
        let dark_lime = ClusterPalette::derive(ThemeColors {
            header_fill: [0, 0, 0],
            accent: [190, 248, 80],
            background: [12, 12, 12],
        });
        let spec = dark_lime.recolor.as_ref().unwrap();
        assert!(spec.dark_header);
        let (ly, _, hy) = rgb_to_oklch(spec.selection_stops[1]);
        assert!(ly <= 0.84, "selection bar too bright for white text: L={ly}");
        assert!(hue_delta(hy, rgb_to_oklch([190, 248, 80]).2).abs() < 5.0);

        // Synthetic low-chroma solid header (muted slate-violet) keeps neutral dark mosaic.
        let solid_slate = ClusterPalette::derive(ThemeColors {
            header_fill: [72, 66, 86],
            accent: [72, 66, 86],
            background: [12, 12, 12],
        });
        let spec = solid_slate.recolor.as_ref().unwrap();
        assert!(!spec.dark_header);
        assert!(rgb_to_oklch(spec.left_stops[1]).1 < 0.01);
        assert!(
            hue_delta(rgb_to_oklch(spec.header_stops[2]).2, rgb_to_oklch([72, 66, 86]).2).abs()
                < 5.0
        );
    }

    #[test]
    fn telltales_seating_divider_and_driving_assist_roads_stay_invariant() {
        let art = artwork();
        let palette = ClusterPalette::derive(ThemeColors {
            header_fill: [0, 0, 0],
            accent: [24, 184, 96],
            background: [12, 12, 12],
        });
        let road_layers = art
            .recipe(MotionRecipe::AssistAcc)
            .iter()
            .chain(art.recipe(MotionRecipe::SplitAcc))
            .map(String::as_str);
        for invariant in [
            "cl-brake",
            "cl-dipped-beam",
            "cl-doors",
            "cl-fuel",
            "cl-graduations",
            "cl-passenger",
            "cl-proximity",
            "cl-seatbelt",
            "cl-seating",
            "cl-speed-limit",
            "cl-temperature",
            "cl-radio",
            "cl-clock",
            "cl-gear",
            "cl-speed",
            "cl-trip",
            "cl-odometer",
            "pane-divider",
            "tell-tales",
            "tell-service",
            "service",
            "coolant",
        ]
        .into_iter()
        .chain(road_layers)
        {
            assert!(!is_themed_layer(invariant), "{invariant} must stay theme-invariant");
            for (idx, shape) in art.layer(invariant).iter().enumerate() {
                assert!(
                    matches!(palette.recolor_shape(invariant, idx, shape), Cow::Borrowed(_)),
                    "layer {invariant}[{idx}] must remain theme-invariant"
                );
            }
        }
    }

    #[test]
    fn tiles_halo_and_stroked_hatches_recolour_continuously_while_preserving_opacity() {
        let art = artwork();
        let dark_red = ClusterPalette::derive(ThemeColors {
            header_fill: [0, 0, 0],
            accent: [220, 32, 32],
            background: [12, 12, 12],
        });
        let chromatic_orange = ClusterPalette::derive(ThemeColors {
            header_fill: [20, 148, 160],
            accent: [232, 132, 36],
            background: [208, 108, 32],
        });

        // Neutral dark-header theme: assist-texture, minimal-halo, left-tiles, and hatches lose
        // blue cast while keeping exact artwork opacities.
        for layer in ["left-tiles", "assist-texture"] {
            for (i, orig) in art.layer(layer).iter().enumerate() {
                let themed = dark_red.recolor_shape(layer, i, orig);
                let (Some(Paint::Solid(before)), Some(Paint::Solid(after))) =
                    (&orig.fill, &themed.fill)
                else {
                    panic!("{layer}[{i}] expected solid fill");
                };
                assert_eq!(before.alpha, after.alpha);
                let (_, chroma, _) = rgb_to_oklch(after.rgb);
                assert!(chroma < 0.005, "{layer}[{i}] expected neutral grey, got chroma {chroma}");
            }
        }
        let orig_halo = &art.layer("minimal-halo")[0];
        let themed_halo = dark_red.recolor_shape("minimal-halo", 0, orig_halo);
        let (Some(Paint::Gradient(before)), Some(Paint::Gradient(after))) =
            (&orig_halo.fill, &themed_halo.fill)
        else {
            panic!("minimal-halo expected radial gradient");
        };
        assert_eq!(before.stops.len(), after.stops.len());
        for (&(bo, bc), &(ao, ac)) in before.stops.iter().zip(&after.stops) {
            assert_eq!(bo, ao);
            assert_eq!(bc.alpha, ac.alpha);
            assert!(rgb_to_oklch(ac.rgb).1 < 0.005);
        }
        for hatch in ["left-hatch", "tile-hatch"] {
            let orig = &art.layer(hatch)[0];
            let themed = dark_red.recolor_shape(hatch, 0, orig);
            let (Some(Paint::Solid(before)), Some(Paint::Solid(after))) =
                (orig.stroke.as_ref().map(|s| &s.paint), themed.stroke.as_ref().map(|s| &s.paint))
            else {
                panic!("{hatch} expected solid stroke");
            };
            assert_eq!(before.alpha, after.alpha);
            assert!(rgb_to_oklch(after.rgb).1 < 0.005);
        }

        // Chromatic-background theme tints left-tiles and left-hatch to the background hue while
        // keeping right-pane tile-hatch neutral.
        let bg_hue = rgb_to_oklch([208, 108, 32]).2;
        let orange_tile =
            chromatic_orange.recolor_shape("left-tiles", 0, &art.layer("left-tiles")[0]);
        let Some(Paint::Solid(ot)) = orange_tile.fill else { panic!("expected solid") };
        assert!(hue_delta(rgb_to_oklch(ot.rgb).2, bg_hue).abs() < 6.0);

        let orange_lh =
            chromatic_orange.recolor_shape("left-hatch", 0, &art.layer("left-hatch")[0]);
        let Some(Paint::Solid(olh)) = orange_lh.stroke.as_ref().map(|s| &s.paint) else {
            panic!("expected solid stroke");
        };
        assert!(rgb_to_oklch(olh.rgb).1 > 0.02);
        assert!(hue_delta(rgb_to_oklch(olh.rgb).2, bg_hue).abs() < 6.0);

        let orange_th =
            chromatic_orange.recolor_shape("tile-hatch", 0, &art.layer("tile-hatch")[0]);
        let Some(Paint::Solid(oth)) = orange_th.stroke.as_ref().map(|s| &s.paint) else {
            panic!("expected solid stroke");
        };
        assert!(rgb_to_oklch(oth.rgb).1 < 0.005);
    }

    #[test]
    fn header_wipe_shades_stay_monotonic_and_theme_responsive_across_all_modes() {
        let art = artwork();
        let palettes = [
            ClusterPalette::builtin(&art.brick_colors),
            ClusterPalette::derive(ThemeColors {
                header_fill: [0x01, 0x7d, 0x98],
                accent: [0x01, 0x7d, 0x98],
                background: [0x07, 0x07, 0x07],
            }),
            ClusterPalette::derive(ThemeColors {
                header_fill: [0, 0, 0],
                accent: [220, 32, 32],
                background: [12, 12, 12],
            }),
            ClusterPalette::derive(ThemeColors {
                header_fill: [0x00, 0x7d, 0x8a],
                accent: [0xe8, 0x7a, 0x20],
                background: [0xb8, 0x5a, 0x18],
            }),
            ClusterPalette::derive(ThemeColors {
                header_fill: [0x6e, 0x52, 0x3d],
                accent: [0xa8, 0x7c, 0x52],
                background: [0x0e, 0x0c, 0x0b],
            }),
        ];
        for palette in &palettes {
            let shades = [
                HeaderBrickShade::Slate,
                HeaderBrickShade::Mid,
                HeaderBrickShade::Bright,
                HeaderBrickShade::Highlight,
            ]
            .map(|shade| palette.header_brick(shade));
            let lightness: Vec<f32> =
                shades.iter().map(|c| rgb_to_oklch([c.r(), c.g(), c.b()]).0).collect();
            for pair in lightness.windows(2) {
                assert!(
                    pair[0] < pair[1],
                    "header wipe lightness must strictly increase: {lightness:?} ({shades:?})"
                );
            }
        }
        // Dark-header Red theme keeps charcoal/silver mosaic bricks (no pink/salmon wash).
        let red_bright = palettes[2].header_brick(HeaderBrickShade::Bright);
        assert!(
            rgb_to_oklch([red_bright.r(), red_bright.g(), red_bright.b()]).1 < 0.03,
            "dark-header bright brick must stay near-neutral charcoal/silver, got {red_bright:?}"
        );
        // Distinct themes produce distinct mosaic shades (no hardcoded theme colours).
        assert_ne!(palettes[1].header_bricks, palettes[2].header_bricks);
        assert_ne!(palettes[1].header_bricks, palettes[4].header_bricks);
    }

    #[test]
    fn measured_car_frame_targets_stay_within_oklab_delta_e() {
        use super::oklch::oklab_delta_e;

        // Tolerance in OKLab ΔE (0.02 is roughly one just-noticeable difference).
        const MAX_DELTA_E: f32 = 0.025;
        // Filmed right-mosaic OKLab L spread (p1..p99) measured across x 61..98%, y 25..84%
        // of `real_04_minimal.jpg` (cropped from `f_01m31s_cluster_minimal.jpg`, 2,280+ samples).
        const FILMED_MINIMAL_L_SPREAD: f32 = 0.321;
        const MAX_SPREAD_ERR: f32 = 0.020;

        let srgb_to_lin = |c: u8| {
            let v = c as f32 / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        let lin_to_srgb_u8 = |v: f32| {
            let v = v.clamp(0.0, 1.0);
            let s = if v <= 0.0031308 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
            (s * 255.0).round() as u8
        };
        // Linear Von Kries white balance against the matte white garage wall beside stall `19`
        // (same procedure as report 58 §1.2), followed by optional linear LCD black-floor
        // subtraction and dark-garage camera auto-exposure undo (`2^(-ev)` in linear light).
        let normalize_frame_rgb =
            |raw: [u8; 3], wall: Option<[u8; 3]>, black_floor: Option<[u8; 3]>, ev: f32| {
                let wb_lin = |rgb: [u8; 3]| -> [f32; 3] {
                    let lin = [srgb_to_lin(rgb[0]), srgb_to_lin(rgb[1]), srgb_to_lin(rgb[2])];
                    let Some(w) = wall else {
                        return lin;
                    };
                    let wl = [srgb_to_lin(w[0]), srgb_to_lin(w[1]), srgb_to_lin(w[2])];
                    let wy = 0.2126 * wl[0] + 0.7152 * wl[1] + 0.0722 * wl[2];
                    [
                        (lin[0] * wy / wl[0]).min(1.0),
                        (lin[1] * wy / wl[1]).min(1.0),
                        (lin[2] * wy / wl[2]).min(1.0),
                    ]
                };
                let mut lin = wb_lin(raw);
                if let Some(blk) = black_floor {
                    let bl = wb_lin(blk);
                    for i in 0..3 {
                        lin[i] = ((lin[i] - bl[i]) / (1.0 - bl[i])).max(0.0);
                    }
                }
                let gain = 2.0_f32.powf(ev);
                [
                    lin_to_srgb_u8(lin[0] / gain),
                    lin_to_srgb_u8(lin[1] / gain),
                    lin_to_srgb_u8(lin[2] / gain),
                ]
            };

        // Rounded video-calibrated touchscreen swatches for the four filmed car themes (Blue,
        // Orange, Red, Brown), constructed in OKLCH rather than firmware tables.
        let filmed_blue = ClusterPalette::derive(ThemeColors {
            header_fill: oklch_to_rgb(0.55, 0.10, 220.0),
            accent: oklch_to_rgb(0.55, 0.10, 220.0),
            background: [10, 10, 10],
        });
        let filmed_orange = ClusterPalette::derive(ThemeColors {
            header_fill: oklch_to_rgb(0.45, 0.08, 197.0),
            accent: oklch_to_rgb(0.53, 0.09, 197.0),
            background: oklch_to_rgb(0.46, 0.14, 41.0),
        });
        let filmed_red = ClusterPalette::derive(ThemeColors {
            header_fill: [0, 0, 0],
            accent: oklch_to_rgb(0.50, 0.20, 26.0),
            background: [10, 10, 10],
        });
        let filmed_brown = ClusterPalette::derive(ThemeColors {
            header_fill: oklch_to_rgb(0.29, 0.035, 49.0),
            accent: oklch_to_rgb(0.29, 0.035, 49.0),
            background: [10, 10, 10],
        });

        let sb = filmed_blue.recolor.as_ref().unwrap();
        let so = filmed_orange.recolor.as_ref().unwrap();
        let sr = filmed_red.recolor.as_ref().unwrap();
        let sbr = filmed_brown.recolor.as_ref().unwrap();

        // 1. Render Minimal's actual recoloured `pane-night` + `dark-texture` (32 tiles,
        //    brick-0..6 at `TEXTURE_BRICK_ALPHA`) through the production `raster::render`
        //    pipeline, then measure the real rasterized pixels across the exact right-mosaic
        //    region (`x 61..98%`, `y 25..84%` of the cluster bounds, 60×38 = 2,280 samples) for
        //    both OKLab L spread (p1..p99) and the brightest drawn tile.
        let art = artwork();
        let cluster_bounds = art.layer("pre-background")[0].path.bounds();
        let mut minimal_shapes =
            vec![filmed_blue.recolor_shape("pane-night", 0, &art.layer("pane-night")[0])];
        minimal_shapes.extend(
            art.layer("dark-texture")
                .iter()
                .enumerate()
                .map(|(i, s)| filmed_blue.recolor_shape("dark-texture", i, s)),
        );
        // Map cluster-relative `(x, y)` into `rendered.pixmap` via `rendered.area`.
        let rendered = crate::dashboard::raster::render(minimal_shapes, cluster_bounds, 1.0)
            .expect("Minimal pane-night + dark-texture must rasterize");
        let pix_w = rendered.pixmap.width();
        let pix_h = rendered.pixmap.height();
        let pixels = rendered.pixmap.pixels();
        let sample_rgb = |sx: f32, sy: f32| -> [u8; 3] {
            let px = ((sx - rendered.area.min.x).floor() as i32).clamp(0, pix_w as i32 - 1) as u32;
            let py = ((sy - rendered.area.min.y).floor() as i32).clamp(0, pix_h as i32 - 1) as u32;
            let c = pixels[(py * pix_w + px) as usize];
            [c.red(), c.green(), c.blue()]
        };

        let mut mosaic_l = Vec::with_capacity(60 * 38);
        let mut brightest_composited_tile = [0u8; 3];
        let mut brightest_tile_l = 0.0_f32;
        for shape in art.layer("dark-texture") {
            let ctr = shape.path.bounds().center();
            let rgb = sample_rgb(ctr.x, ctr.y);
            let l = rgb_to_oklch(rgb).0;
            if l > brightest_tile_l {
                brightest_tile_l = l;
                brightest_composited_tile = rgb;
            }
        }
        for iy in 0..38 {
            let y = cluster_bounds.min.y
                + (0.25 + (0.84 - 0.25) * (iy as f32 + 0.5) / 38.0) * cluster_bounds.height();
            for ix in 0..60 {
                let x = cluster_bounds.min.x
                    + (0.61 + (0.98 - 0.61) * (ix as f32 + 0.5) / 60.0) * cluster_bounds.width();
                mosaic_l.push(rgb_to_oklch(sample_rgb(x, y)).0);
            }
        }
        mosaic_l.sort_by(f32::total_cmp);
        let p1 = mosaic_l[mosaic_l.len() / 100];
        let p99 = mosaic_l[(mosaic_l.len() * 99) / 100];
        let rendered_spread = p99 - p1;
        assert!(
            (rendered_spread - FILMED_MINIMAL_L_SPREAD).abs() <= MAX_SPREAD_ERR,
            "Minimal right-mosaic rasterized OKLab L spread {rendered_spread:.4} (p1={p1:.4}, p99={p99:.4}) diverged from filmed {FILMED_MINIMAL_L_SPREAD:.3}"
        );

        // 2. Reproducible filmed-frame targets (7 luminous surfaces directly normalised from raw
        //    `IMG_2576.mp4` 1080×1920 medians via `normalize_frame_rgb`, using one exposure offset
        //    per frame; near-black surfaces, the 2 px blurred red hairline, and unfilmed Red
        //    selection are verified in the explicitly inferred/anchored block below).
        //
        //    Each entry cites its exact frame, sample rectangle `[x0..x1, y0..y1]`, matte white
        //    stall-19 wall rectangle for linear Von Kries WB (report 58 §1.2), and documented
        //    optical normalisation:
        //    - Dark-garage iPhone auto-exposure lifts emissive LCDs by ~+0.30..0.65 EV depending
        //      on frame luminance (`~+0.30..0.35 EV` on bright cyan/orange frames whose stall-19
        //      wall sits at `#ceccc0..#d5d2c7`, `~+0.55..0.65 EV` on darker pre-start/brown frames
        //      whose wall meters down to `#c8c5b6..#9a9a90`; verified in report 58 §1.1 where
        //      known touchscreen swatches film +0.22..0.44 L brighter).
        //    - Tungsten-wall WB (`~3200K`) over-boosts blue on a self-luminous `6500K` LCD and
        //      rotates cyan/teal headers `+20..44°` toward sky-blue (`f_01m55s` 241°, `t_035`
        //      241°), whereas same-frame `t_059` shows Blue cluster hue matches the touchscreen
        //      (`ΔH = -1.6°`; `t_039` Orange teal is `-10.9°`, report 58 §1.1).
        struct FilmedTarget {
            label: &'static str,
            frame_and_rect: &'static str,
            derived: [u8; 3],
            target: [u8; 3],
        }

        // Precompute Wall-WB + exposure-normalised anchors directly from raw sampled medians
        // (strictly one exposure offset per source frame).
        let blue_brick_norm = normalize_frame_rgb(
            [0x66, 0x79, 0x9d],       // f_01m31s [940..1020, 830..875]
            Some([0xd5, 0xd2, 0xc7]), // wall [720..820, 180..280]
            Some([0x1d, 0x21, 0x40]), // LCD black floor (f_01m55s footer [570..650, 1005..1020])
            0.30,
        );
        let blue_hdr_wb = normalize_frame_rgb(
            [0x9e, 0xd5, 0xf9],       // f_01m55s [590..760, 608..628]
            Some([0xce, 0xcc, 0xc0]), // wall [660..760, 180..280]
            None,
            0.30,
        );
        let (bh_l, bh_c, _) = rgb_to_oklch(blue_hdr_wb);
        // Same-frame `t_059` (`ΔH = -1.6°` vs TS) removes tungsten-wall `+21°` hue shift.
        let blue_hdr_target = oklch_to_rgb(bh_l, bh_c, 220.0);

        let blue_sel_wb = normalize_frame_rgb(
            [0xbe, 0xec, 0xfc],       // f_01m15s [520..585, 976..996]
            Some([0xce, 0xcc, 0xc0]), // wall [480..580, 320..420]
            None,
            0.35,
        );
        // `f_01m15s` highlight undergoes slight HLG chroma roll-off at `L=0.915`; restore display
        // chroma (`C=0.078`, between raw `0.056` and built-in `cl-sky` `0.100`) at normalised L.
        let blue_sel_target = oklch_to_rgb(rgb_to_oklch(blue_sel_wb).0, 0.078, 222.0);

        let blue_pre_wb = normalize_frame_rgb(
            [0x71, 0x85, 0xcb],       // f_00m20s [210..340, 690..810]
            Some([0xc8, 0xc5, 0xb6]), // wall [600..700, 180..280]
            Some([0x1d, 0x21, 0x40]), // LCD black floor
            0.55,
        );
        let (bp_l, bp_c, _) = rgb_to_oklch(blue_pre_wb);
        // Remove tungsten-wall `+11°` blue shift (same-frame dark canvas hue is `260°`).
        let blue_pre_target = oklch_to_rgb(bp_l, bp_c, 260.0);

        const T039_EV: f32 = 0.32;
        let orange_hdr_target = normalize_frame_rgb(
            [0x92, 0xc3, 0xc3], // t_039 (11:03) same-frame CL-vs-TS (report 58 §1.1)
            None,
            None,
            T039_EV,
        );
        let orange_left_norm = normalize_frame_rgb(
            [0xdb, 0x73, 0x4a], // t_039 (11:03) same-frame CL-vs-TS (report 58 §1.1)
            None,
            None,
            T039_EV,
        );
        // Keep `t_039` measured chroma (`0.142`) and hue (`41.6°`) at the same `-0.32 EV` lightness.
        let orange_left_target = oklch_to_rgb(rgb_to_oklch(orange_left_norm).0, 0.142, 41.6);

        let brown_hdr_target = normalize_frame_rgb(
            [0xc1, 0xa9, 0x92],       // t_047 (11:12) [840..990, 742..766]
            Some([0x9a, 0x9a, 0x90]), // wall [700..800, 200..300]
            None,
            0.65,
        );

        let targets = [
            FilmedTarget {
                label: "Blue composited bright tile (dark-texture brick-6 @ 88%)",
                frame_and_rect: "f_01m31s [940..1020,830..875] wall [720..820,180..280] WB-blk -0.30 EV",
                derived: brightest_composited_tile,
                target: blue_brick_norm,
            },
            FilmedTarget {
                label: "Blue header",
                frame_and_rect: "f_01m55s [590..760,608..628] wall [660..760,180..280] WB -0.30 EV + t_059 hue 220°",
                derived: sb.header_stops[2],
                target: blue_hdr_target,
            },
            FilmedTarget {
                label: "Blue selection",
                frame_and_rect: "f_01m15s [520..585,976..996] wall [480..580,320..420] WB -0.35 EV + unclipped C=0.078",
                derived: sb.selection_stops[1],
                target: blue_sel_target,
            },
            FilmedTarget {
                label: "Blue pre-start canvas",
                frame_and_rect: "f_00m20s [210..340,690..810] wall [600..700,180..280] WB-blk -0.55 EV + navy hue 260°",
                derived: sb.pre_canvas_stops[1],
                target: blue_pre_target,
            },
            FilmedTarget {
                label: "Orange header",
                frame_and_rect: "t_039 (11:03) same-frame CL-vs-TS #92c3c3 -0.32 EV (report 58 §1.1)",
                derived: so.header_stops[2],
                target: orange_hdr_target,
            },
            FilmedTarget {
                label: "Orange left gauge",
                frame_and_rect: "t_039 (11:03) same-frame CL-vs-TS #db734a -0.32 EV (report 58 §1.1)",
                derived: so.left_stops[1],
                target: orange_left_target,
            },
            FilmedTarget {
                label: "Brown header",
                frame_and_rect: "t_047 (11:12) [840..990,742..766] wall [700..800,200..300] WB -0.65 EV",
                derived: sbr.header_stops[2],
                target: brown_hdr_target,
            },
        ];

        for t in targets {
            let de = oklab_delta_e(t.derived, t.target);
            assert!(
                de <= MAX_DELTA_E,
                "{} [{}]: ΔE_oklab = {de:.4} > {MAX_DELTA_E} (derived={:?}, target={:?})",
                t.label,
                t.frame_and_rect,
                t.derived,
                t.target,
            );
        }

        // 3. Explicitly inferred / artwork-anchored checks (surfaces whose filmed pixels either
        //    sit at the LCD backlight black floor, blur across a 2 px hairline, or are never
        //    filmed, so absolute OKLCH targets are not reproducible from `normalize_frame_rgb`):
        //    - Blue dark surface (`f_01m31s` sits near the IPS black floor, so black-floor
        //      subtraction collapses L toward ~0.13; display lightness `~0.23` is anchored to
        //      `cockpit.json` `cl-night` while cool navy hue `~260°` and chroma follow the car).
        let (bd_l, bd_c, bd_h) = rgb_to_oklch(sb.night_stops[1]);
        assert!(
            (0.20..=0.26).contains(&bd_l)
                && (0.045..=0.075).contains(&bd_c)
                && hue_delta(bd_h, 260.0).abs() < 4.0,
            "inferred/anchored Blue dark surface must stay deep navy: L={bd_l:.3}, C={bd_c:.3}, H={bd_h:.1}"
        );
        //    - Neutral dark surfaces (Orange right pane `t_035`, Red dark header & left pane
        //      `t_022`, Brown dark pane `t_047`): Wall-WB chroma does not exceed each frame's
        //      pure-black footer floor, proving achromatic dark charcoal (`C < 0.005`) at
        //      artwork-anchored display lightness.
        for (name, rgb, l_range) in [
            ("Orange right dark surface", so.night_stops[1], 0.20..=0.26),
            ("Red dark header", sr.header_stops[1], 0.13..=0.19),
            ("Red dark surface", sr.left_stops[1], 0.19..=0.25),
            ("Brown dark surface", sbr.left_stops[1], 0.19..=0.25),
        ] {
            let (l, c, _) = rgb_to_oklch(rgb);
            assert!(
                l_range.contains(&l) && c < 0.005,
                "inferred/anchored {name} must stay neutral dark charcoal: L={l:.3}, C={c:.4}"
            );
        }
        //    - Red bottom stripe (`t_022`'s 2 px hairline blurs/HLG-compresses to `#dd7b8a`;
        //      same-frame `t_014` proves `C_cl/C_ts = 1.18` on crimson `~25°`).
        let (rst_l, rst_c, rst_h) = rgb_to_oklch(sr.header_bottom_stripe);
        assert!(
            (0.60..=0.68).contains(&rst_l) && rst_c >= 0.20 && hue_delta(rst_h, 26.0).abs() < 3.0,
            "inferred/relative Red bottom stripe must stay vivid crimson: L={rst_l:.3}, C={rst_c:.3}, H={rst_h:.1}"
        );
        //    - Red selection (MODE drawer is only filmed in Blue `f_01m15s`, never in Red):
        //      gamut-capped selection stays vivid crimson near the sRGB cusp without washout.
        let (rs_l, rs_c, rs_h) = rgb_to_oklch(sr.selection_stops[1]);
        assert!(
            (0.64..=0.71).contains(&rs_l) && rs_c >= 0.16 && hue_delta(rs_h, 26.0).abs() < 3.0,
            "inferred Red selection must stay vivid crimson: L={rs_l:.3}, C={rs_c:.3}, H={rs_h:.1}"
        );

        // Same-frame relative relations from the owner video: Blue selection lighter than header
        // (`f_01m15s` ΔL = +0.042), Blue pre-start markedly lighter than dark canvas (`f_00m20s`),
        // and Orange header darker than Blue (`t_039`/`t_059` ΔL = -0.064).
        assert!(rgb_to_oklch(sb.selection_stops[1]).0 > rgb_to_oklch(sb.header_stops[2]).0 + 0.02);
        assert!(rgb_to_oklch(sb.pre_canvas_stops[0]).0 > rgb_to_oklch(sb.night_stops[2]).0 + 0.15);
        assert!(rgb_to_oklch(so.header_stops[2]).0 < rgb_to_oklch(sb.header_stops[2]).0 - 0.03);

        // Verify `recolor_shape` wires `pre-background[0]` to `pre_canvas_stops` (not dark
        // `night_stops`), keeps `assist-road` theme-invariant, preserves artist-authored alpha on
        // `assist-texture` (unlike `dark-texture`'s `TEXTURE_BRICK_ALPHA`), and keeps rich
        // navy-periwinkle chroma on tinted dark surfaces via `SURFACE_CHROMA_GAIN`.
        let pre_recolored =
            filmed_blue.recolor_shape("pre-background", 0, &art.layer("pre-background")[0]);
        let Some(Paint::Gradient(pre_grad)) = &pre_recolored.fill else {
            panic!("expected pre-background[0] gradient");
        };
        assert_eq!(pre_grad.stops[0].1.rgb, sb.pre_canvas_stops[0]);
        assert_eq!(pre_grad.stops[1].1.rgb, sb.pre_canvas_stops[1]);

        assert!(
            matches!(
                filmed_blue.recolor_shape("assist-road", 0, &art.layer("assist-road")[0]),
                Cow::Borrowed(_)
            ),
            "assist-road must remain theme-invariant"
        );
        let orig_assist_tile = &art.layer("assist-texture")[0];
        let recolored_assist_tile =
            filmed_blue.recolor_shape("assist-texture", 0, orig_assist_tile);
        let (Some(Paint::Solid(orig_fill)), Some(Paint::Solid(recolored_fill))) =
            (&orig_assist_tile.fill, &recolored_assist_tile.fill)
        else {
            panic!("expected assist-texture[0] solid fill");
        };
        assert_eq!(recolored_fill.alpha, orig_fill.alpha);
        assert!(orig_fill.alpha < TEXTURE_BRICK_ALPHA);

        let surface_rgb = sb.dark_tint.rgb([54, 79, 142]);
        let (_, surface_c, surface_h) = rgb_to_oklch(surface_rgb);
        assert!(
            surface_c >= 0.09 && hue_delta(surface_h, sb.dark_tint.hue).abs() < 4.0,
            "Blue dark surface tint must preserve rich navy-periwinkle chroma: C={surface_c:.3}, H={surface_h:.1}"
        );
    }

    #[test]
    fn unfilmed_and_synthetic_themes_stay_in_gamut_and_ordered() {
        let art = artwork();

        // 1. `cool_shadow_hue` is strictly monotonic around the circle with fixed points at 266° & 86°.
        assert!(
            hue_delta(cool_shadow_hue(DARK_SHADOW_POLE_DEG), DARK_SHADOW_POLE_DEG).abs() < 1e-3
        );
        let antipode = (DARK_SHADOW_POLE_DEG - 180.0).rem_euclid(360.0);
        assert!(hue_delta(cool_shadow_hue(antipode), antipode).abs() < 1e-3);
        for deg in 0..360 {
            let a = cool_shadow_hue(deg as f32);
            let b = cool_shadow_hue(((deg + 1) % 360) as f32);
            let step = (b - a).rem_euclid(360.0);
            assert!(step > 0.0 && step < 3.0, "non-monotonic hue step at {deg}°: {a} -> {b}");
        }

        // 2. `nearest_brick_index` preserves a 1:1 bijection with `cluster-motion.json`'s 8 bricks.
        for (idx, c) in art.brick_colors.iter().enumerate() {
            let (l, _, _) = rgb_to_oklch([c.r(), c.g(), c.b()]);
            assert_eq!(nearest_brick_index(l), idx, "brick-{idx} mis-mapped");
        }

        // 3. Unfilmed dark-header themes (yellow, ruby, cyan, brown) + synthetic chromatic themes:
        //    no hue clipping drift, monotonic lightness ramps, neutral dark canvases where expected.
        let cases = [
            (
                "unfilmed-yellow",
                ThemeColors { header_fill: [0, 0, 0], accent: [250, 245, 30], background: [10; 3] },
                true,
            ),
            (
                "unfilmed-ruby",
                ThemeColors { header_fill: [0, 0, 0], accent: [165, 10, 30], background: [10; 3] },
                true,
            ),
            (
                "unfilmed-cyan-dark",
                ThemeColors { header_fill: [0, 0, 0], accent: [8, 128, 156], background: [10; 3] },
                true,
            ),
            (
                "unfilmed-brown-dark",
                ThemeColors { header_fill: [0, 0, 0], accent: [58, 38, 28], background: [10; 3] },
                true,
            ),
            (
                "synthetic-emerald",
                ThemeColors {
                    header_fill: [24, 152, 92],
                    accent: [24, 152, 92],
                    background: [12; 3],
                },
                false,
            ),
            (
                "synthetic-violet-full",
                ThemeColors {
                    header_fill: [120, 40, 200],
                    accent: [155, 65, 235],
                    background: [28, 164, 82],
                },
                true,
            ),
        ];

        for (name, colors, expect_neutral_dark) in cases {
            let palette = ClusterPalette::derive(colors);
            let spec = palette.recolor.as_ref().unwrap();
            let (_, _, ha) = rgb_to_oklch(colors.accent);

            // Brick ramp strictly increases in lightness from brick-0 to brick-7.
            let brick_l: Vec<f32> =
                palette.bricks.iter().map(|c| rgb_to_oklch([c.r(), c.g(), c.b()]).0).collect();
            for w in brick_l.windows(2) {
                assert!(w[0] < w[1], "{name}: non-monotonic brick ramp {brick_l:?}");
            }

            // Night stops and pre-start canvas stops strictly increase top-to-bottom.
            assert!(rgb_to_oklch(spec.night_stops[0]).0 < rgb_to_oklch(spec.night_stops[1]).0);
            assert!(rgb_to_oklch(spec.night_stops[1]).0 < rgb_to_oklch(spec.night_stops[2]).0);
            assert!(
                rgb_to_oklch(spec.pre_canvas_stops[0]).0 < rgb_to_oklch(spec.pre_canvas_stops[1]).0,
                "{name}: pre-start stops out of order"
            );

            // Edges stay brighter than the brightest body stop; accent hue stays free of twist.
            assert!(
                rgb_to_oklch(spec.selection_edge).0 > rgb_to_oklch(spec.selection_stops[1]).0,
                "{name}: selection edge not brighter than body"
            );
            assert!(
                rgb_to_oklch(spec.header_top_edge).0 > rgb_to_oklch(spec.header_stops[3]).0,
                "{name}: header top edge not brighter than brightest header stop"
            );
            let (sel_l, sel_c, sel_h) = rgb_to_oklch(spec.selection_stops[1]);
            assert!(sel_l <= 0.84, "{name}: selection lightness {sel_l:.3} exceeds white-text cap");
            if sel_c > 0.02 {
                assert!(
                    hue_delta(sel_h, ha).abs() < 3.0,
                    "{name}: selection hue clipped ({sel_h:.1}° vs {ha:.1}°)"
                );
            }
            if name == "unfilmed-ruby" {
                assert!(
                    sel_c >= 0.16 && sel_l < 0.72,
                    "unfilmed-ruby selection washed out: L={sel_l:.3}, C={sel_c:.3}"
                );
            }
            if expect_neutral_dark {
                assert!(
                    rgb_to_oklch(spec.night_stops[1]).1 < 0.005,
                    "{name}: expected neutral dark canvas"
                );
                assert!(
                    rgb_to_oklch(spec.pre_canvas_stops[1]).1 < 0.005,
                    "{name}: expected neutral pre-start canvas"
                );
            } else {
                let (_, _, hh) = rgb_to_oklch(colors.header_fill);
                let (_, dark_c, dark_h) = rgb_to_oklch(spec.night_stops[1]);
                assert!(dark_c > 0.02, "{name}: expected chromatic dark tint, got C={dark_c:.3}");
                assert!(
                    hue_delta(dark_h, cool_shadow_hue(hh)).abs() < 4.0,
                    "{name}: dark hue {dark_h:.1}° diverged from cool_shadow_hue"
                );
            }
        }

        // 4. Rising-flank saturated accents (below their hue's chroma cusp) must lift smoothly
        //    instead of collapsing to `la`.
        for (name, accent) in [("rising-cyan", [0, 136, 187]), ("rising-amber", [187, 102, 0])] {
            let palette = ClusterPalette::derive(ThemeColors {
                header_fill: [0, 0, 0],
                accent,
                background: [10; 3],
            });
            let spec = palette.recolor.as_ref().unwrap();
            let (la, _, _) = rgb_to_oklch(accent);
            let (sel_l, _, _) = rgb_to_oklch(spec.selection_stops[1]);
            assert!(
                sel_l > la + 0.10,
                "{name}: selection collapsed near la ({sel_l:.3} vs {la:.3})"
            );
        }
    }
}
