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
//!      and boosting chroma (`HEADER_SOLID_CHROMA_GAIN`, gamut-clipped at constant `(L, H)`).
//! 2. **Left gauge mosaic (`CHROMATIC_BG_CHROMA_MIN`, `CHROMATIC_BG_LIGHTNESS_MIN`):**
//!    - When `Cb >= CHROMATIC_BG_CHROMA_MIN && Lb >= CHROMATIC_BG_LIGHTNESS_MIN` (fitted to the
//!      filmed orange full-colour theme), the left gauge pane takes a vivid mosaic gradient around
//!      `Hb` (`LEFT_CHROMATIC_*`) clamped below `0.65` lightness so white speed and gear digits
//!      stay legible, while the right pane and footer stay neutral dark charcoal.
//!    - Otherwise (fitted to the filmed blue, red, and brown dark-canvas themes), both panes use
//!      the dark mosaic lightness ramp (`LEFT_DARK_STOP_L`, `NIGHT_STOP_L`, `BRICK_LIGHTNESS`).
//! 3. **Ambient tint on dark surfaces (`DARK_TINT_*`):**
//!    - Strongly chromatic solid-header themes on dark canvases (`Ch > DARK_TINT_CHROMA_FLOOR`,
//!      fitted to the filmed blue theme vs. neutral dark canvases in red, brown, and orange's right
//!      pane) carry a capped cool/warm tint (`<= DARK_TINT_CHROMA_MAX`) into dark mosaic surfaces,
//!      bricks, footer, and road surfaces. All other themes keep `c_dark = 0` (true neutral grey).
//! 4. **Selection highlight (`SELECTION_*`) and inferred elements:**
//!    - The MODE drawer selection highlight follows `Ha` near the sRGB chroma cusp so saturated
//!      reds stay crimson; its upper lightness cap (`SELECTION_L_MAX = 0.72`) is **inferred** so
//!      bright unfilmed accents (such as yellow) remain readable behind white drawer labels.
//!    - Harmonized 3D driving-assist roads (`ROAD_*`), CAN turn-by-turn guidance accents
//!      (`GUIDANCE_*`), and recolouring of the pre-start backdrop (`pre-background`) are
//!      **inferred** from the same perceptual model.
//!
//! When no local firmware package is available (e.g. `--vnc` attach mode), [`ClusterPalette::builtin`]
//! keeps the cockpit artwork's own colours untouched (`Cow::Borrowed`) and uses the artwork's
//! built-in brick and guidance colours directly.

mod oklch;

use std::borrow::Cow;

use eframe::egui::{Color32, pos2};
pub use nac_image::theme::{ThemeColors, ThemeTable};

use oklch::{oklch_to_rgb, rgb_to_oklch};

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
// Mode classification thresholds (fitted to the 4 filmed real-car themes)
// ---------------------------------------------------------------------------

/// Header lightness below this threshold selects dark-charcoal header + opaque accent stripe
/// (fitted to the filmed red theme vs. solid teal/blue/brown headers).
const DARK_HEADER_LIGHTNESS_MAX: f32 = 0.12;

/// Minimum touchscreen backdrop chroma and lightness to tint the cluster's left gauge mosaic
/// (fitted to the filmed full-colour orange theme vs. near-black red/blue/brown canvases).
const CHROMATIC_BG_CHROMA_MIN: f32 = 0.04;
const CHROMATIC_BG_LIGHTNESS_MIN: f32 = 0.20;

/// Minimum solid-header chroma before carrying subtle ambient tint into dark mosaic surfaces
/// (fitted to the filmed blue theme's cool dark mosaic vs. brown's neutral dark mosaic).
const DARK_TINT_CHROMA_FLOOR: f32 = 0.045;
const DARK_TINT_CHROMA_SLOPE: f32 = 0.55;
const DARK_TINT_CHROMA_MAX: f32 = 0.032;

// ---------------------------------------------------------------------------
// Header bar derivation parameters
// ---------------------------------------------------------------------------

/// Solid-header perceptual lift and chroma boost (fitted to filmed orange/teal, blue, and brown
/// top bars) plus four horizontal gradient lightness/chroma offsets matching `cl-header-art[0]`.
const HEADER_SOLID_L_EXP: f32 = 0.52;
const HEADER_SOLID_L_MIN: f32 = 0.46;
const HEADER_SOLID_L_MAX: f32 = 0.78;
const HEADER_SOLID_CHROMA_GAIN: f32 = 1.30;
const HEADER_SOLID_STOP_DL: [f32; 4] = [-0.012, -0.045, 0.008, 0.025];
const HEADER_SOLID_STOP_C_SCALE: [f32; 4] = [1.00, 1.05, 1.00, 0.95];
const HEADER_SOLID_TOP_EDGE_DL: f32 = 0.14;
const HEADER_SOLID_TOP_EDGE_L_MAX: f32 = 0.95;
const HEADER_SOLID_TOP_EDGE_C_SCALE: f32 = 0.55;
const HEADER_SOLID_TOP_EDGE_ALPHA: f32 = 0.60;
const HEADER_SOLID_BOTTOM_EDGE_DL: f32 = 0.16;
const HEADER_SOLID_BOTTOM_EDGE_L_MAX: f32 = 0.96;
const HEADER_SOLID_BOTTOM_EDGE_C_SCALE: f32 = 0.50;
const HEADER_SOLID_BOTTOM_EDGE_ALPHA: f32 = 0.40;

/// Dark-header charcoal stops and opaque bottom accent stripe (fitted to filmed red theme).
const HEADER_DARK_STOP_L: [f32; 4] = [0.17, 0.15, 0.18, 0.20];
const HEADER_DARK_STOP_CHROMA: f32 = 0.003;
const HEADER_DARK_TOP_EDGE_L: f32 = 0.32;
const HEADER_DARK_TOP_EDGE_CHROMA: f32 = 0.004;
const HEADER_DARK_TOP_EDGE_ALPHA: f32 = 0.35;
const HEADER_DARK_STRIPE_L_EXP: f32 = 0.65;
const HEADER_DARK_STRIPE_L_MIN: f32 = 0.54;
const HEADER_DARK_STRIPE_L_MAX: f32 = 0.94;
const HEADER_DARK_STRIPE_CHROMA_GAIN: f32 = 1.15;

/// Scene-unit height of the crisp opaque bottom accent stripe baked into `cl-header-art[2]` and
/// `pre-background[2]` on dark-header themes (`~2 px` at default window scale; fitted to red).
const DARK_HEADER_STRIPE_HEIGHT: f32 = 3.5;

// ---------------------------------------------------------------------------
// Gauge backdrop, dark mosaic, bricks, footer, selection, road & guidance
// ---------------------------------------------------------------------------

/// Chromatic left gauge mosaic parameters (fitted to filmed full-colour orange theme).
const LEFT_CHROMATIC_L_EXP: f32 = 0.65;
const LEFT_CHROMATIC_L_MIN: f32 = 0.42;
const LEFT_CHROMATIC_L_MAX: f32 = 0.65;
const LEFT_CHROMATIC_CHROMA_GAIN: f32 = 1.15;
const LEFT_CHROMATIC_STOP_DL: [f32; 3] = [0.030, 0.0, -0.055];
const LEFT_CHROMATIC_STOP_C_SCALE: [f32; 3] = [1.00, 1.00, 1.05];
const LEFT_CHROMATIC_TILE_DL: f32 = 0.22;
const LEFT_CHROMATIC_TILE_L_MAX: f32 = 0.94;
const LEFT_CHROMATIC_TILE_C_SCALE: f32 = 0.65;

/// Dark left gauge mosaic, night pane, and footer lightness/chroma ramps (fitted to filmed blue,
/// red, and brown dark canvases; lightness ramps mirror `cockpit.json`).
const LEFT_DARK_STOP_L: [f32; 3] = [0.17, 0.22, 0.28];
const LEFT_DARK_STOP_C_SCALE: [f32; 3] = [0.90, 1.05, 1.25];
const LEFT_DARK_TILE_L: f32 = 0.78;
const LEFT_DARK_TILE_C_SCALE: f32 = 1.10;
const NIGHT_STOP_L: [f32; 3] = [0.185, 0.228, 0.285];
const NIGHT_STOP_C_SCALE: [f32; 3] = [0.95, 1.10, 1.25];
const FOOTER_STOP_L: [f32; 2] = [0.18, 0.15];
const FOOTER_STOP_C_SCALE: f32 = 0.70;

/// Eight-step OKLCH lightness ramp lifted from `cluster-motion.json`'s `brick-0..7`.
const BRICK_LIGHTNESS: [f32; BRICK_COLORS] =
    [0.190, 0.219, 0.240, 0.264, 0.300, 0.349, 0.388, 0.449];
const BRICK_CHROMA_MIN_SCALE: f32 = 0.80;
const BRICK_CHROMA_SPAN_SCALE: f32 = 1.20;

/// MODE drawer selection highlight bar (fitted to filmed themes; upper lightness cap inferred so
/// high-luminance unfilmed accents stay legible behind white drawer labels).
const SELECTION_L_EXP: f32 = 0.72;
const SELECTION_L_MIN: f32 = 0.52;
const SELECTION_L_MAX: f32 = 0.72;
const SELECTION_CHROMA_GAIN: f32 = 1.15;
const SELECTION_STOP_DL: [f32; 3] = [-0.04, 0.04, -0.01];
const SELECTION_STOP_C_SCALE: [f32; 3] = [1.00, 0.95, 1.00];
const SELECTION_EDGE_DL: f32 = 0.14;
const SELECTION_EDGE_L_MAX: f32 = 0.95;
const SELECTION_EDGE_C_SCALE: f32 = 0.60;

/// Inferred chroma cap for the Personal backdrop and tinted driving-aid road surfaces.
const SURFACE_CHROMA_GAIN: f32 = 1.40;
const ROAD_BLUE_CHROMA_MIN: f32 = 0.03;
const ROAD_BLUE_HUE_MIN_DEG: f32 = 195.0;
const ROAD_BLUE_HUE_MAX_DEG: f32 = 275.0;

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
/// themed cluster sprites when switching themes while keeping tell-tales, lamps, graduations, and
/// static plates cached).
pub(super) fn is_themed_layer(layer_id: &str) -> bool {
    PERSONAL_BACKGROUND.contains(&layer_id)
        || matches!(
            layer_id,
            "cl-header-art"
                | "cl-fixed-instruments"
                | "cl-status-strip"
                | "selection"
                | "dark-left"
                | "pane-night"
                | "dark-texture"
                | "split-texture"
                | "assist-texture"
                | "assist-road"
                | "split-road"
                | "pre-background"
                | "service"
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
    night_stops: [[u8; 3]; 3],
    footer_stops: [[u8; 3]; 2],
    selection_stops: [[u8; 3]; 3],
    selection_edge: [u8; 3],
    surface_chroma: f32,
    dark_hue: f32,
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

        let (c_dark, h_dark) = if !dark_header
            && !chromatic_background
            && ch > DARK_TINT_CHROMA_FLOOR
        {
            (((ch - DARK_TINT_CHROMA_FLOOR) * DARK_TINT_CHROMA_SLOPE).min(DARK_TINT_CHROMA_MAX), hh)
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

        let (left_stops, left_tile) = if chromatic_background {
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
            (
                stops,
                oklch_to_rgb(
                    (l_left + LEFT_CHROMATIC_TILE_DL).min(LEFT_CHROMATIC_TILE_L_MAX),
                    c_left * LEFT_CHROMATIC_TILE_C_SCALE,
                    hb,
                ),
            )
        } else {
            let stops = std::array::from_fn(|i| {
                oklch_to_rgb(LEFT_DARK_STOP_L[i], c_dark * LEFT_DARK_STOP_C_SCALE[i], h_dark)
            });
            (stops, oklch_to_rgb(LEFT_DARK_TILE_L, c_dark * LEFT_DARK_TILE_C_SCALE, h_dark))
        };

        let bricks = std::array::from_fn(|i| {
            let frac = i as f32 / (BRICK_COLORS - 1) as f32;
            let c = c_dark * (BRICK_CHROMA_MIN_SCALE + BRICK_CHROMA_SPAN_SCALE * frac);
            rgb_color32(oklch_to_rgb(BRICK_LIGHTNESS[i], c, h_dark))
        });

        let night_stops = std::array::from_fn(|i| {
            oklch_to_rgb(NIGHT_STOP_L[i], c_dark * NIGHT_STOP_C_SCALE[i], h_dark)
        });

        let footer_stops = std::array::from_fn(|i| {
            oklch_to_rgb(FOOTER_STOP_L[i], c_dark * FOOTER_STOP_C_SCALE, h_dark)
        });

        let l_sel = la.powf(SELECTION_L_EXP).clamp(SELECTION_L_MIN, SELECTION_L_MAX);
        let c_sel = ca * SELECTION_CHROMA_GAIN;
        let selection_stops = std::array::from_fn(|i| {
            oklch_to_rgb(l_sel + SELECTION_STOP_DL[i], c_sel * SELECTION_STOP_C_SCALE[i], ha)
        });
        let selection_edge = oklch_to_rgb(
            (l_sel + SELECTION_EDGE_DL).min(SELECTION_EDGE_L_MAX),
            c_sel * SELECTION_EDGE_C_SCALE,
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
                night_stops,
                footer_stops,
                selection_stops,
                selection_edge,
                surface_chroma: c_dark * SURFACE_CHROMA_GAIN,
                dark_hue: h_dark,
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
            ("cl-fixed-instruments", _) => map_solid_fill(shape, spec.left_tile, None),
            ("cl-status-strip", 0) => map_fill_stops(shape, &spec.footer_stops),
            ("selection", 0) => map_fill_stops(shape, &spec.selection_stops),
            ("selection", 1) => map_solid_fill(shape, spec.selection_edge, None),
            ("dark-left" | "pane-night", 0) => map_fill_stops(shape, &spec.night_stops),
            (layer, _) if PERSONAL_BACKGROUND.contains(&layer) => {
                // Use the theme hue without quantizing the three fills to mosaic shades.
                let Some(Paint::Solid(c)) = shape.fill else {
                    return Cow::Borrowed(shape);
                };
                let (l, chroma, _) = rgb_to_oklch(c.rgb);
                map_solid_fill(
                    shape,
                    oklch_to_rgb(l, chroma.min(spec.surface_chroma), spec.dark_hue),
                    None,
                )
            }
            ("dark-texture" | "split-texture" | "assist-texture", _) => {
                let Some(Paint::Solid(c)) = shape.fill else {
                    return Cow::Borrowed(shape);
                };
                let (l, _, _) = rgb_to_oklch(c.rgb);
                let brick = self.bricks[nearest_brick_index(l)];
                map_solid_fill(shape, [brick.r(), brick.g(), brick.b()], None)
            }
            ("assist-road" | "split-road", _) => spec.recolor_road_shape(shape),
            ("pre-background", 0) => {
                map_fill_stops(shape, &[spec.night_stops[0], spec.night_stops[2]])
            }
            ("pre-background", 1) => map_fill_stops(
                shape,
                &[spec.header_stops[0], spec.header_stops[1], spec.header_stops[3]],
            ),
            ("service", 0) => map_fill_stops(shape, &[spec.left_stops[1], spec.left_stops[0]]),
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

    fn recolor_road_shape<'a>(&self, shape: &'a Shape) -> Cow<'a, Shape> {
        let mut changed = false;
        let fill = shape.fill.as_ref().map(|paint| {
            let (next, c) = self.recolor_road_paint(paint);
            changed |= c;
            next
        });
        let stroke = shape.stroke.as_ref().map(|stroke| {
            let (paint, c) = self.recolor_road_paint(&stroke.paint);
            changed |= c;
            Stroke { paint, ..stroke.clone() }
        });
        if !changed {
            return Cow::Borrowed(shape);
        }
        Cow::Owned(Shape { path: shape.path.clone(), rule: shape.rule, fill, stroke })
    }

    fn recolor_road_paint(&self, paint: &Paint) -> (Paint, bool) {
        match paint {
            Paint::Solid(color) => {
                let (rgb, changed) = self.recolor_road_rgb(color.rgb);
                (Paint::Solid(Color { rgb, alpha: color.alpha }), changed)
            }
            Paint::Gradient(grad) => {
                let mut changed = false;
                let stops = grad
                    .stops
                    .iter()
                    .map(|&(offset, color)| {
                        let (rgb, c) = self.recolor_road_rgb(color.rgb);
                        changed |= c;
                        (offset, Color { rgb, alpha: color.alpha })
                    })
                    .collect();
                (Paint::Gradient(Gradient { stops, ..grad.clone() }), changed)
            }
        }
    }

    /// Damps cool blue road-surface tints while leaving neutral speculars and red tail-lights
    /// intact.
    fn recolor_road_rgb(&self, rgb: [u8; 3]) -> ([u8; 3], bool) {
        let (l, c, h) = rgb_to_oklch(rgb);
        if c > ROAD_BLUE_CHROMA_MIN && (ROAD_BLUE_HUE_MIN_DEG..=ROAD_BLUE_HUE_MAX_DEG).contains(&h)
        {
            (oklch_to_rgb(l, c.min(self.surface_chroma), self.dark_hue), true)
        } else {
            (rgb, false)
        }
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

fn nearest_brick_index(lightness: f32) -> usize {
    BRICK_LIGHTNESS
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
    use crate::dashboard::art::{FillRule, GradientShape, artwork, geometry};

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
        for id in ["rpm-dial", "assist-band-1", "assist-car", "trip-badges", "temp-tracks"] {
            assert!(!is_themed_layer(id));
            assert!(matches!(palette.recolor_shape(id, 0, &art.layer(id)[0]), Cow::Borrowed(_)));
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
        assert_grad("pane-night", 0, 3);
        for tex in ["dark-texture", "split-texture", "assist-texture"] {
            assert!(!art.layer(tex).is_empty());
            for i in 0..art.layer(tex).len() {
                assert_solid(tex, i);
            }
        }
        assert_grad("pre-background", 0, 2);
        assert_grad("pre-background", 1, 3);
        assert_solid("pre-background", 2);
        assert_grad("service", 0, 2);
        for layer in [
            "cl-header-art",
            "cl-fixed-instruments",
            "cl-status-strip",
            "selection",
            "dark-left",
            "pane-night",
            "dark-texture",
            "split-texture",
            "assist-texture",
            "assist-road",
            "split-road",
            "pre-background",
            "service",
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
        assert!(ly <= 0.77, "selection bar too bright for white text: L={ly}");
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
    fn telltales_seating_and_red_road_taillights_stay_invariant() {
        let art = artwork();
        let palette = ClusterPalette::derive(ThemeColors {
            header_fill: [0, 0, 0],
            accent: [24, 184, 96],
            background: [12, 12, 12],
        });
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
            "tell-tales",
            "self-test",
            "coolant",
        ] {
            assert!(!is_themed_layer(invariant));
            for (idx, shape) in art.layer(invariant).iter().enumerate() {
                assert!(
                    matches!(palette.recolor_shape(invariant, idx, shape), Cow::Borrowed(_)),
                    "layer {invariant}[{idx}] must remain theme-invariant"
                );
            }
        }
        // `service[0]` (card backdrop) follows the theme while icons & text (`1..`) stay invariant.
        assert!(matches!(
            palette.recolor_shape("service", 0, &art.layer("service")[0]),
            Cow::Owned(_)
        ));
        for (idx, shape) in art.layer("service").iter().enumerate().skip(1) {
            assert!(
                matches!(palette.recolor_shape("service", idx, shape), Cow::Borrowed(_)),
                "service[{idx}] icons/text must remain theme-invariant"
            );
        }
        // Synthetic road shape with a red tail-light stroke and blue fill: red stays untouched,
        // blue damps to true neutral grey on a dark-header green theme.
        let road = Shape {
            path: geometry::Path { segments: vec![geometry::Segment::MoveTo(pos2(0.0, 0.0))] },
            rule: FillRule::NonZero,
            fill: Some(Paint::Gradient(Gradient {
                shape: GradientShape::Linear { from: pos2(0.0, 0.0), to: pos2(1.0, 0.0) },
                stops: vec![
                    (0.0, Color { rgb: [40, 80, 150], alpha: 1.0 }),
                    (1.0, Color { rgb: [255, 255, 255], alpha: 1.0 }),
                ],
                transform: geometry::Affine::IDENTITY,
            })),
            stroke: Some(Stroke {
                paint: Paint::Solid(Color { rgb: [250, 140, 148], alpha: 1.0 }),
                width: 2.0,
                cap: super::super::art::Cap::Butt,
                join: super::super::art::Join::Miter,
                dash: None,
            }),
        };
        let out = palette.recolor_shape("assist-road", 0, &road);
        assert_eq!(out.stroke, road.stroke, "red road tail-light must remain unchanged");
        let Some(Paint::Gradient(grad)) = &out.fill else { panic!("expected gradient") };
        let damped = grad.stops[0].1.rgb;
        let spread = damped.into_iter().max().unwrap() - damped.into_iter().min().unwrap();
        assert!(
            spread <= 1,
            "neutral dark-header theme must damp blue road stop to true grey, got {damped:?}"
        );
        assert_eq!(grad.stops[1].1.rgb, [255, 255, 255], "white specular stays white");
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
}
