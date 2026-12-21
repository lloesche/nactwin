//! Upper-panel startup, welcome splash, pre-start prompt, and ignition self-test composition.
//!
//! Owns `pre-start.json`'s `welcomeOrder` (sculpted chrome chevrons, warm glow, and outlined
//! `CITROËN` wordmark), the multi-shade staggered pre-start header brick wipe, `pre-start.json`'s
//! `drawOrder` (equal frosted pedal/START medallions, separate `pre-start-text`, and perimeter
//! lamps/units), and `cluster-motion.json`'s 7.2 s ignition self-test (`tell-tales` +
//! `tell-service`, `recipes.self-test`, `recipes.bulbs` split between the 3.3 s lamps and 5.5 s
//! `bulb-coolant`, and transparent `recipes.service` with table-driven `km/h` and duplicate
//! telltale suppression).

use eframe::egui::{Rect, pos2};

use super::compose::{
    Fade, HeaderBrickShade, Op, Paint, REVEAL_OCCLUDED_MS, ReadingGroup, TELLTALE_BRAKE,
    TELLTALE_PROXIMITY, push_clipped, push_faded,
};
use super::timing::{DRAWER_ROWS, LEFT_SWEEP_COLS, MOSAIC_COLS, Schedule, Timing, smooth};
use crate::dashboard::art::MotionRecipe;

/// Pre-start placeholder digit layers replaced by live cluster font readings (`FieldId::Trip` and
/// `FieldId::Odometer`).
const PRE_START_PLACEHOLDERS: [&str; 2] = ["pre-trip", "pre-odometer"];

/// Ordered centre layers from `pre-start.json`'s `welcomeOrder`, composited into one cached
/// sprite so glow and wordmark never cross-bleed while fading out.
pub(in crate::dashboard) const WELCOME_LAYERS: &[&str] =
    &["pre-welcome-chrome", "pre-welcome-glow", "pre-welcome-wordmark"];

/// Left-bezel `STOP` and `SERVICE` lamps outside the cluster glass (0..3.3 s).
pub(in crate::dashboard) const TELL_TALES_GROUP: &[&str] = &["tell-tales", "tell-service"];

/// Bottom-strip bulb-check lamps in `recipes.bulbs` that extinguish together at 3.3 s (keeping
/// ring+glyph layers paired in exact recipe order).
pub(in crate::dashboard) const SHORT_BULBS_GROUP: &[&str] = &[
    "bulb-proximity",
    "bulb-seat",
    "bulb-alert",
    "bulb-park",
    "bulb-alert-glyph",
    "bulb-park-glyph",
    "bulb-pump",
    "bulb-reserve",
];

/// Bottom-strip coolant lamp from `recipes.bulbs`, held until 5.5 s.
pub(in crate::dashboard) const COOLANT_BULB_LAYER: &str = "bulb-coolant";

/// Pre-start parking-brake lamp layer ID (shared between `PRE_START_LAYERS` and
/// `SHORT_BULBS_GROUP` self-test suppression).
const PRE_PARKING_BRAKE_LAYER: &str = "pre-parking-brake";

/// Whether a pre-start artwork layer belongs to the persistent perimeter (shown during both the
/// Citroën splash and the brake+START prompt) or the centre prompt itself.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PreStartRole {
    Perimeter,
    Prompt,
}

/// One pre-start layer entry in `pre-start.json` `drawOrder` (after `pre-background`).
#[derive(Clone, Copy)]
struct PreStartLayer {
    id: &'static str,
    role: PreStartRole,
    needs_handbrake: bool,
    reveal: Fade,
}

impl PreStartLayer {
    const fn perimeter(id: &'static str, needs_handbrake: bool, reveal: Fade) -> Self {
        Self { id, role: PreStartRole::Perimeter, needs_handbrake, reveal }
    }

    const fn prompt(id: &'static str, reveal: Fade) -> Self {
        Self { id, role: PreStartRole::Prompt, needs_handbrake: false, reveal }
    }
}

/// Pre-start layers (after `pre-background`) in `pre-start.json` `drawOrder` with their ignition
/// fade-out windows. Validated against `Artwork::pre_start` by [`check_pre_start_order`].
const PRE_START_LAYERS: [PreStartLayer; 8] = [
    PreStartLayer::perimeter("pre-passenger", false, Fade::Out(1450.0, 1800.0)),
    PreStartLayer::prompt("pre-pedals", Fade::Out(400.0, 670.0)),
    PreStartLayer::prompt("pre-message", Fade::Out(530.0, 800.0)),
    PreStartLayer::prompt("pre-start-badge", Fade::Out(400.0, 670.0)),
    PreStartLayer::prompt("pre-start-text", Fade::Out(400.0, 670.0)),
    PreStartLayer::perimeter(PRE_PARKING_BRAKE_LAYER, true, Fade::Out(720.0, 1000.0)),
    PreStartLayer::perimeter("pre-trip-unit", false, Fade::Out(720.0, 1000.0)),
    PreStartLayer::perimeter("pre-odometer-unit", false, Fade::Out(720.0, 1000.0)),
];

/// Static hold of the Citroën welcome splash before the header wipe begins (`3.0 s`).
const PRE_START_SPLASH_HOLD_MS: u32 = 3000;
/// Duration of the header brick wipe phase after the static logo hold (`1.2 s`).
const HEADER_WIPE_DURATION_MS: u32 = 1200;
/// Total duration of the pre-start Citroën splash (`3.0 s` hold + `1.2 s` header brick wipe).
pub(super) const PRE_START_SPLASH_MS: u32 = PRE_START_SPLASH_HOLD_MS + HEADER_WIPE_DURATION_MS;
/// Number of staggered horizontal brick columns across the pre-start header wipe.
const HEADER_WIPE_COLS: usize = LEFT_SWEEP_COLS + MOSAIC_COLS;
/// Wipe-local (`0..=1200 ms`) splash logo fade-out (`0..200 ms`) and brake+START prompt fade-in
/// (`200..500 ms`), so the prompt is already at full brightness while the header wipe crosses
/// mid-screen (`650 ms` into the wipe / `3650 ms` total).
const WIPE_LOGO_OUT_END_MS: f32 = 200.0;
const WIPE_PROMPT_IN_END_MS: f32 = 500.0;
/// Wipe-local (`0..=1200 ms`) header wipe geometry & choreography constants.
const HEADER_LINE_SWEEP_MS: f32 = 220.0;
const HEADER_LINE_HEIGHT: f32 = 2.6;
const HEADER_LINE_GLOW_OUT_START_MS: f32 = 960.0;
const HEADER_LINE_GLOW_OUT_END_MS: f32 = 1195.0;
const HEADER_TRACK_FADE_MS: f32 = 140.0;
const HEADER_WIPE_DELAY_MS: f32 = 180.0;
const HEADER_WIPE_STAGGER_MS: f32 = 58.0;
const HEADER_WIPE_WAKE_SCALE: f32 = 0.30;
const HEADER_WIPE_FADE_MS: f32 = 120.0;
const HEADER_WIPE_SLIDE_MS: f32 = 180.0;
const HEADER_WIPE_MOSAIC_IN_MS: f32 = 90.0;
const HEADER_WIPE_SETTLE_START_MS: f32 = 860.0;
const HEADER_WIPE_SETTLE_STAGGER_MS: f32 = 10.0;
const HEADER_WIPE_SETTLE_FADE_MS: f32 = 230.0;

/// Per-column mosaic recipe for the pre-start header brick wipe: a primary theme-derived shade
/// partitioned around an inner staggered sub-brick `(accent, left_frac, right_frac)` in `0.0..=1.0`.
#[derive(Clone, Copy)]
struct HeaderColSpec {
    primary: HeaderBrickShade,
    accent: HeaderBrickShade,
    left: f32,
    right: f32,
}

impl HeaderColSpec {
    const fn new(
        primary: HeaderBrickShade,
        accent: HeaderBrickShade,
        left: f32,
        right: f32,
    ) -> Self {
        Self { primary, accent, left, right }
    }
}

const HEADER_WIPE_PATTERN: [HeaderColSpec; HEADER_WIPE_COLS] = [
    HeaderColSpec::new(HeaderBrickShade::Bright, HeaderBrickShade::Highlight, 0.55, 0.90),
    HeaderColSpec::new(HeaderBrickShade::Mid, HeaderBrickShade::Slate, 0.0, 0.38),
    HeaderColSpec::new(HeaderBrickShade::Bright, HeaderBrickShade::Slate, 0.0, 0.45),
    HeaderColSpec::new(HeaderBrickShade::Bright, HeaderBrickShade::Highlight, 0.68, 1.0),
    HeaderColSpec::new(HeaderBrickShade::Mid, HeaderBrickShade::Slate, 0.68, 1.0),
    HeaderColSpec::new(HeaderBrickShade::Bright, HeaderBrickShade::Slate, 0.0, 0.52),
    HeaderColSpec::new(HeaderBrickShade::Bright, HeaderBrickShade::Highlight, 0.45, 0.85),
    HeaderColSpec::new(HeaderBrickShade::Mid, HeaderBrickShade::Slate, 0.25, 0.55),
    HeaderColSpec::new(HeaderBrickShade::Bright, HeaderBrickShade::Highlight, 0.22, 0.60),
    HeaderColSpec::new(HeaderBrickShade::Bright, HeaderBrickShade::Slate, 0.10, 0.50),
];

/// Timeline schedule for the pre-start splash (static during `0..3000 ms`, active `3000..4200 ms`).
pub const PRE_START_SPLASH_SCHEDULE: Schedule =
    Schedule::windowed(PRE_START_SPLASH_MS, &[(PRE_START_SPLASH_HOLD_MS, PRE_START_SPLASH_MS)]);

/// `pre-background` shape slices (`[0]` slate canvas, `[1..3]` header fill and bottom hairline).
const PRE_BG_CANVAS: Paint = Paint::LayerSlice { id: "pre-background", start: 0, end: 1 };
const PRE_BG_HEADER: Paint = Paint::LayerSlice { id: "pre-background", start: 1, end: 3 };

/// One ignition self-test layer or recipe group from `cluster-motion.json`, together with its
/// fade-in/fade-out windows relative to `START` (`0..7200 ms`) and any base-frame [`Paint`] ops it
/// replaces (`opacity *= 1.0 - alpha`) while active.
#[derive(Clone, Copy)]
struct SelfTestSlot {
    paint: Paint,
    fade_in: Option<(u32, u32)>,
    fade_out: (u32, u32),
    suppresses: &'static [Paint],
}

impl SelfTestSlot {
    fn alpha(self, t_ms: f32) -> f32 {
        let alpha_in = self.fade_in.map_or(1.0, |(a, b)| smooth(t_ms, a as f32, b as f32));
        let alpha_out = 1.0 - smooth(t_ms, self.fade_out.0 as f32, self.fade_out.1 as f32);
        alpha_in * alpha_out
    }
}

/// Ignition bulb-check lamps and transparent oil/service status lines timed from real-car startup
/// footage. `SHORT_BULBS_GROUP` suppresses duplicate parking-brake / proximity lamps
/// (`pre-parking-brake`, plus `Telltales::entries()`'s `cl-proximity` and `cl-brake`, leaving
/// `cl-doors` active); `MotionRecipe::Service` hides the lower-left speed unit (`recipes.type`'s
/// `speed-unit` `km/h`), cruise/limiter indicator (`Paint::Regulation`), and speed-limit sign
/// (`Paint::SpeedLimit`) while visible.
const SELF_TEST_SLOTS: [SelfTestSlot; 5] = [
    SelfTestSlot {
        paint: Paint::Group(TELL_TALES_GROUP),
        fade_in: None,
        fade_out: (3150, 3300),
        suppresses: &[],
    },
    SelfTestSlot {
        paint: Paint::Recipe(MotionRecipe::SelfTest),
        fade_in: None,
        fade_out: (3150, 3300),
        suppresses: &[],
    },
    SelfTestSlot {
        paint: Paint::Group(SHORT_BULBS_GROUP),
        fade_in: None,
        fade_out: (3150, 3300),
        suppresses: &[
            Paint::Layer(PRE_PARKING_BRAKE_LAYER),
            Paint::Layer(TELLTALE_PROXIMITY),
            Paint::Layer(TELLTALE_BRAKE),
        ],
    },
    SelfTestSlot {
        paint: Paint::Layer(COOLANT_BULB_LAYER),
        fade_in: None,
        fade_out: (5350, 5500),
        suppresses: &[],
    },
    SelfTestSlot {
        paint: Paint::Recipe(MotionRecipe::Service),
        fade_in: Some((900, 1150)),
        fade_out: (6900, 7200),
        suppresses: &[Paint::Layer("speed-unit"), Paint::Regulation, Paint::SpeedLimit],
    },
];

/// Collects all fade-in/fade-out active windows and total duration directly from
/// [`SELF_TEST_SLOTS`] so the self-test schedule has one source of truth.
const fn self_test_windows() -> ([(u32, u32); SELF_TEST_SLOTS.len() * 2], usize, u32) {
    let mut windows = [(0u32, 0u32); SELF_TEST_SLOTS.len() * 2];
    let mut n = 0;
    let mut max_end = 0;
    let mut i = 0;
    while i < SELF_TEST_SLOTS.len() {
        let slot = SELF_TEST_SLOTS[i];
        if let Some(w) = slot.fade_in {
            windows[n] = w;
            n += 1;
            if w.1 > max_end {
                max_end = w.1;
            }
        }
        windows[n] = slot.fade_out;
        n += 1;
        if slot.fade_out.1 > max_end {
            max_end = slot.fade_out.1;
        }
        i += 1;
    }
    (windows, n, max_end)
}

const SELF_TEST_WINDOWS: ([(u32, u32); SELF_TEST_SLOTS.len() * 2], usize, u32) =
    self_test_windows();

/// Timeline schedule for the ignition self-test, derived directly from [`SELF_TEST_SLOTS`]:
/// active only inside fade ramps so [`super::timing::Timeline::next_change`] sleeps on plateaus.
pub const SELF_TEST_SCHEDULE: Schedule =
    Schedule::windowed(SELF_TEST_WINDOWS.2, SELF_TEST_WINDOWS.0.split_at(SELF_TEST_WINDOWS.1).0);

/// Every startup, welcome, pre-start, and self-test artwork layer ID emitted by this module.
pub fn required_layers() -> impl Iterator<Item = &'static str> {
    let pre_start = PRE_START_LAYERS.iter().map(|entry| entry.id);
    let self_test = SELF_TEST_SLOTS
        .iter()
        .flat_map(|slot| match &slot.paint {
            Paint::Layer(id) => std::slice::from_ref(id),
            Paint::Group(ids) => *ids,
            _ => &[],
        })
        .copied();
    std::iter::once("pre-background")
        .chain(WELCOME_LAYERS.iter().copied())
        .chain(pre_start)
        .chain(self_test)
}

fn strip_placeholders(order: &[String]) -> Vec<&str> {
    order.iter().map(String::as_str).filter(|id| !PRE_START_PLACEHOLDERS.contains(id)).collect()
}

/// Validates that `pre-start.json`'s `drawOrder` (minus the two font-replaced digit placeholders)
/// matches `PRE_START_LAYERS` in membership and exact paint order.
pub fn check_pre_start_order(draw_order: &[String]) -> Result<(), String> {
    let actual = strip_placeholders(draw_order);
    let expected: Vec<&str> = std::iter::once("pre-background")
        .chain(PRE_START_LAYERS.iter().map(|entry| entry.id))
        .collect();
    if actual != expected {
        return Err(format!(
            "pre-start.json drawOrder {actual:?} diverges from composer order {expected:?}"
        ));
    }
    Ok(())
}

/// Validates that `pre-start.json`'s `welcomeOrder` (minus the two font-replaced digit
/// placeholders) matches the pre-start perimeter around [`WELCOME_LAYERS`] in exact paint order.
pub fn check_welcome_order(welcome_order: &[String]) -> Result<(), String> {
    let actual = strip_placeholders(welcome_order);
    let mut expected = Vec::with_capacity(1 + PRE_START_LAYERS.len());
    expected.push("pre-background");
    let mut welcome_inserted = false;
    for entry in PRE_START_LAYERS {
        match entry.role {
            PreStartRole::Perimeter => expected.push(entry.id),
            PreStartRole::Prompt if !welcome_inserted => {
                expected.extend_from_slice(WELCOME_LAYERS);
                welcome_inserted = true;
            }
            PreStartRole::Prompt => {}
        }
    }
    if actual != expected {
        return Err(format!(
            "pre-start.json welcomeOrder {actual:?} diverges from composer order {expected:?}"
        ));
    }
    Ok(())
}

/// Validates that `cluster-motion.json`'s `recipes.bulbs` matches [`SHORT_BULBS_GROUP`] plus
/// [`COOLANT_BULB_LAYER`] in exact order.
pub fn check_bulbs_recipe(bulbs: &[String]) -> Result<(), String> {
    let coolant_count = bulbs.iter().filter(|id| id.as_str() == COOLANT_BULB_LAYER).count();
    if coolant_count != 1 {
        return Err(format!(
            "cluster-motion.json: recipes.bulbs must contain {COOLANT_BULB_LAYER} once, got {coolant_count}"
        ));
    }
    let short_actual: Vec<&str> =
        bulbs.iter().map(String::as_str).filter(|&id| id != COOLANT_BULB_LAYER).collect();
    if short_actual != SHORT_BULBS_GROUP {
        return Err(format!(
            "cluster-motion.json: recipes.bulbs short lamps {short_actual:?} diverge from {SHORT_BULBS_GROUP:?}"
        ));
    }
    Ok(())
}

/// Emits the pre-start layers in `pre-start.json` order, inserting [`WELCOME_LAYERS`] in the
/// centre slot immediately before the prompt layers when `logo_alpha > 0.0`.
fn push_pre_start_layers(
    handbrake: bool,
    logo_alpha: f32,
    alpha_for: impl Fn(PreStartLayer) -> f32,
    ops: &mut Vec<Op>,
) {
    let mut logo_inserted = false;
    for entry in PRE_START_LAYERS {
        if !logo_inserted && entry.role == PreStartRole::Prompt {
            push_faded(ops, Paint::Group(WELCOME_LAYERS), logo_alpha);
            logo_inserted = true;
        }
        if !entry.needs_handbrake || handbrake {
            push_faded(ops, Paint::Layer(entry.id), alpha_for(entry));
        }
    }
}

/// Display list for the steady pre-start prompt (`UpperDisplay::PreStart`).
pub fn steady_pre_start(handbrake: bool) -> Vec<Op> {
    let mut ops = Vec::with_capacity(10);
    ops.push(Op::layer("pre-background"));
    push_pre_start_layers(handbrake, 0.0, |_| 1.0, &mut ops);
    ops.push(Op::faded(Paint::Readings(ReadingGroup::TripOdometer), 1.0));
    ops
}

/// Splash-phase opacities `(logo_alpha, prompt_alpha)` at `splash_ms`.
fn splash_center_alphas(splash_ms: f32) -> (f32, f32) {
    if splash_ms >= PRE_START_SPLASH_MS as f32 {
        return (0.0, 1.0);
    }
    let wipe_ms = splash_ms - PRE_START_SPLASH_HOLD_MS as f32;
    (
        1.0 - smooth(wipe_ms, 0.0, WIPE_LOGO_OUT_END_MS),
        smooth(wipe_ms, WIPE_LOGO_OUT_END_MS, WIPE_PROMPT_IN_END_MS),
    )
}

/// Wipe-local start delay (ms after `PRE_START_SPLASH_HOLD_MS`) for header wipe column `c`.
fn header_col_delay(c: usize, timing: &Timing) -> f32 {
    let rtl = (HEADER_WIPE_COLS - 1 - c) as f32;
    HEADER_WIPE_DELAY_MS
        + rtl * HEADER_WIPE_STAGGER_MS
        + timing.wake_offsets[c % DRAWER_ROWS] * HEADER_WIPE_WAKE_SCALE
}

/// Emits `pre-background` for splash progress `splash_ms`: full layer once complete, or the slate
/// canvas plus the right-to-left staggered multi-shade header mosaic bricks and bright wipe
/// underline during the wipe.
fn push_splash_backdrop(splash_ms: f32, timing: &Timing, ops: &mut Vec<Op>) {
    if splash_ms >= PRE_START_SPLASH_MS as f32 {
        ops.push(Op::layer("pre-background"));
        return;
    }
    ops.push(Op::faded(PRE_BG_CANVAS, 1.0));
    let wipe_ms = splash_ms - PRE_START_SPLASH_HOLD_MS as f32;
    if wipe_ms <= 0.0 {
        return;
    }
    let header = timing.header;
    let line_u = smooth(wipe_ms, 0.0, HEADER_LINE_SWEEP_MS);
    let line_x = header.max.x - header.width() * line_u;
    let strip_max_y = (header.max.y - HEADER_LINE_HEIGHT).max(header.min.y);
    push_header_wipe_columns(wipe_ms, line_x, header, strip_max_y, timing, ops);

    let line_glow =
        1.0 - smooth(wipe_ms, HEADER_LINE_GLOW_OUT_START_MS, HEADER_LINE_GLOW_OUT_END_MS);
    let underline = Rect::from_min_max(pos2(line_x, strip_max_y), header.max);
    if underline.is_positive() {
        push_clipped(
            ops,
            Paint::HeaderBrick { shade: HeaderBrickShade::Highlight, rect: underline },
            line_glow,
            header,
        );
    }
}

/// Emits the staggered right-to-left slate track, revealing `PRE_BG_HEADER` slices, and
/// non-overlapping multi-shade mosaic bricks across `header` above `strip_max_y`.
fn push_header_wipe_columns(
    wipe_ms: f32,
    line_x: f32,
    header: Rect,
    strip_max_y: f32,
    timing: &Timing,
    ops: &mut Vec<Op>,
) {
    let col_w = header.width() / HEADER_WIPE_COLS as f32;
    let track_alpha = smooth(wipe_ms, 0.0, HEADER_TRACK_FADE_MS);
    for (c, spec) in HEADER_WIPE_PATTERN.into_iter().enumerate() {
        let rtl = (HEADER_WIPE_COLS - 1 - c) as f32;
        let col_x = header.min.x + col_w * c as f32;
        let u = wipe_ms - header_col_delay(c, timing);
        let p = smooth(u, 0.0, HEADER_WIPE_SLIDE_MS);
        let split_x = col_x + col_w * (1.0 - p);

        let slate_rect =
            Rect::from_min_max(pos2(col_x.max(line_x), header.min.y), pos2(split_x, strip_max_y));
        if slate_rect.is_positive() {
            push_clipped(
                ops,
                Paint::HeaderBrick { shade: HeaderBrickShade::Slate, rect: slate_rect },
                track_alpha,
                header,
            );
        }

        let reveal_rect =
            Rect::from_min_max(pos2(split_x, header.min.y), pos2(col_x + col_w, header.max.y));
        push_clipped(ops, PRE_BG_HEADER, smooth(u, 0.0, HEADER_WIPE_FADE_MS), reveal_rect);

        let settle_start = HEADER_WIPE_SETTLE_START_MS + rtl * HEADER_WIPE_SETTLE_STAGGER_MS;
        let mosaic_alpha = smooth(u, 0.0, HEADER_WIPE_MOSAIC_IN_MS)
            * (1.0 - smooth(wipe_ms, settle_start, settle_start + HEADER_WIPE_SETTLE_FADE_MS));
        if mosaic_alpha > 0.0 {
            let reveal_strip =
                Rect::from_min_max(pos2(split_x, header.min.y), pos2(col_x + col_w, strip_max_y));
            let spans = [
                (spec.primary, 0.0, spec.left),
                (spec.accent, spec.left, spec.right),
                (spec.primary, spec.right, 1.0),
            ];
            for (shade, a, b) in spans {
                let rect = Rect::from_min_max(
                    pos2(col_x + col_w * a, header.min.y),
                    pos2(col_x + col_w * b, strip_max_y),
                )
                .intersect(reveal_strip);
                if rect.is_positive() {
                    ops.push(Op::clipped(Paint::HeaderBrick { shade, rect }, mosaic_alpha, header));
                }
            }
        }
    }
}

/// Display list for the pre-start Citroën welcome splash (`0..3000 ms`) and staggered right-to-left
/// header-bar brick wipe into the brake+START prompt (`3000..4200 ms`).
///
/// Matches [`steady_pre_start`] at `t_ms = 4200.0` and
/// [`super::compose::reveal_frame`] (`RevealOrigin::PreStart { splash_ms: t_ms }`, `0.0`) for
/// every `t_ms`.
pub fn pre_start_splash_frame(t_ms: f32, handbrake: bool, timing: &Timing) -> Vec<Op> {
    let mut ops = Vec::with_capacity(48);
    push_splash_backdrop(t_ms, timing, &mut ops);
    let (logo_alpha, prompt_alpha) = splash_center_alphas(t_ms);
    push_pre_start_layers(
        handbrake,
        logo_alpha,
        |entry| if entry.role == PreStartRole::Prompt { prompt_alpha } else { 1.0 },
        &mut ops,
    );
    ops.push(Op::faded(Paint::Readings(ReadingGroup::TripOdometer), 1.0));
    ops
}

/// Emits the outgoing pre-start / welcome layers during ignition reveal at `t_ms`.
pub(super) fn push_reveal_pre_start(
    splash_ms: f32,
    t_ms: f32,
    handbrake: bool,
    timing: &Timing,
    ops: &mut Vec<Op>,
) {
    // All four covering cluster regions are opaque by `REVEAL_OCCLUDED_MS`, so drop the occluded
    // pre-start backdrop once covered.
    if t_ms < REVEAL_OCCLUDED_MS {
        push_splash_backdrop(splash_ms, timing, ops);
    }
    let (logo0, prompt0) = splash_center_alphas(splash_ms);
    let logo_alpha = logo0 * Fade::Out(0.0, 400.0).eval(t_ms);
    push_pre_start_layers(
        handbrake,
        logo_alpha,
        |entry| {
            let base = if entry.role == PreStartRole::Prompt { prompt0 } else { 1.0 };
            base * entry.reveal.eval(t_ms)
        },
        ops,
    );
}

/// Applies the ignition self-test pass to a composed upper-panel display list: crossfades out any
/// base-frame op replaced by an active [`SELF_TEST_SLOTS`] entry (duplicate `pre-parking-brake`,
/// `cl-proximity`, and `cl-brake` lamps during `recipes.bulbs`; `speed-unit` `km/h` and
/// `Paint::SpeedLimit` during `recipes.service`), then appends every active slot.
pub fn apply_self_test(t_ms: f32, ops: &mut Vec<Op>) {
    let alphas = SELF_TEST_SLOTS.map(|slot| slot.alpha(t_ms));
    let has_suppression = SELF_TEST_SLOTS
        .iter()
        .zip(alphas)
        .any(|(slot, alpha)| alpha > 0.0 && !slot.suppresses.is_empty());
    if has_suppression {
        ops.retain_mut(|op| {
            for (slot, alpha) in SELF_TEST_SLOTS.iter().zip(alphas) {
                if alpha > 0.0 && slot.suppresses.contains(&op.paint) {
                    op.opacity *= 1.0 - alpha;
                }
            }
            op.opacity > 0.0
        });
    }
    for (slot, alpha) in SELF_TEST_SLOTS.iter().zip(alphas) {
        push_faded(ops, slot.paint, alpha);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::art::artwork;
    use crate::dashboard::motion::compose::{ClusterView, Scene, Telltales, steady_cluster};
    use crate::dashboard::motion::timing::duration_ms;
    use crate::dashboard::raster::render;
    use eframe::egui::{Pos2, Rect, vec2};

    fn timing() -> &'static Timing {
        &artwork().motion_timing
    }

    #[test]
    fn welcome_layers_are_centred_and_rasterise_cleanly() {
        let art = artwork();
        let shapes: Vec<_> = WELCOME_LAYERS.iter().flat_map(|id| art.layer(id).iter()).collect();
        assert!(!shapes.is_empty());
        let bounds = shapes.iter().fold(Rect::NOTHING, |acc, s| acc.union(s.bounds()));
        let cluster_center_x = (1148.65 + 2500.0) * 0.5;
        assert!(
            (bounds.center().x - cluster_center_x).abs() < 2.0,
            "welcome emblem not centred on cluster: {bounds:?}"
        );
        let canvas = Rect::from_min_size(Pos2::ZERO, vec2(2688.0, 1512.0));
        let raster = render(shapes, canvas, 0.5).expect("welcome emblem must rasterise");
        assert!(raster.pixmap.width() > 100 && raster.pixmap.height() > 80);
    }

    #[test]
    fn pre_start_and_welcome_order_checks_catch_reordering_or_missing_layers() {
        let art = artwork();
        assert!(check_pre_start_order(&art.pre_start).is_ok());
        assert!(check_welcome_order(&art.welcome_order).is_ok());

        let mut reordered = art.pre_start.clone();
        reordered.swap(1, 2);
        assert!(check_pre_start_order(&reordered).is_err());

        let mut extra = art.pre_start.clone();
        extra.push("pre-extra".to_owned());
        assert!(check_pre_start_order(&extra).is_err());

        let mut bad_welcome = art.welcome_order.clone();
        bad_welcome.swap(2, 3);
        assert!(check_welcome_order(&bad_welcome).is_err());

        let mut short_welcome = art.welcome_order.clone();
        short_welcome.retain(|id| id != "pre-welcome-glow");
        assert!(check_welcome_order(&short_welcome).is_err());
    }

    #[test]
    fn bulbs_recipe_check_enforces_exact_membership_order_and_ring_glyph_pairing() {
        let bulbs = artwork().recipe(MotionRecipe::Bulbs);
        assert!(check_bulbs_recipe(bulbs).is_ok());
        for (ring, glyph) in [("bulb-alert", "bulb-alert-glyph"), ("bulb-park", "bulb-park-glyph")]
        {
            let r = SHORT_BULBS_GROUP.iter().position(|&id| id == ring).unwrap();
            let g = SHORT_BULBS_GROUP.iter().position(|&id| id == glyph).unwrap();
            assert!(r < g, "ring {ring} must precede glyph {glyph} in SHORT_BULBS_GROUP");
        }
        // Every `cl-*` layer suppressed by `SHORT_BULBS_GROUP` must be a live `Telltales::entries` layer.
        let live_telltales: Vec<&str> =
            Telltales::default().entries().into_iter().map(|(layer, _)| layer).collect();
        let bulb_slot = SELF_TEST_SLOTS
            .iter()
            .find(|slot| slot.paint == Paint::Group(SHORT_BULBS_GROUP))
            .unwrap();
        for paint in bulb_slot.suppresses {
            if let Paint::Layer(id) = *paint
                && id.starts_with("cl-")
            {
                assert!(
                    live_telltales.contains(&id),
                    "bulb suppression {id} missing from Telltales::entries()"
                );
            }
        }

        let mut missing_coolant = bulbs.to_vec();
        missing_coolant.retain(|id| id != COOLANT_BULB_LAYER);
        assert!(check_bulbs_recipe(&missing_coolant).is_err());

        let mut reordered = bulbs.to_vec();
        reordered.swap(0, 1);
        assert!(check_bulbs_recipe(&reordered).is_err());

        let mut extra = bulbs.to_vec();
        extra.push("bulb-extra".to_owned());
        assert!(check_bulbs_recipe(&extra).is_err());
    }

    #[test]
    fn pre_start_splash_holds_welcome_art_wipes_header_and_lands_on_steady_pre_start() {
        let t = timing();
        let splash_ms = duration_ms(PRE_START_SPLASH_SCHEDULE.duration);
        for handbrake in [false, true] {
            let start = pre_start_splash_frame(0.0, handbrake, t);
            assert!(
                start
                    .iter()
                    .any(|op| op.paint == Paint::Group(WELCOME_LAYERS) && op.opacity == 1.0)
            );
            assert!(!start.iter().any(|op| op.paint == Paint::Layer("pre-message")));
            assert_eq!(
                start.iter().any(|op| op.paint == Paint::Layer("pre-parking-brake")),
                handbrake
            );
            assert_eq!(pre_start_splash_frame(1500.0, handbrake, t), start);

            // Every column's slide and mosaic settle must finish cleanly inside HEADER_WIPE_DURATION_MS.
            let wipe_dur = HEADER_WIPE_DURATION_MS as f32;
            for c in 0..HEADER_WIPE_COLS {
                let rtl = (HEADER_WIPE_COLS - 1 - c) as f32;
                assert!(header_col_delay(c, t) + HEADER_WIPE_SLIDE_MS < wipe_dur);
                assert!(
                    HEADER_WIPE_SETTLE_START_MS
                        + rtl * HEADER_WIPE_SETTLE_STAGGER_MS
                        + HEADER_WIPE_SETTLE_FADE_MS
                        < wipe_dur
                );
            }

            // Early wipe (3100 ms): slate track never pops left of the sweeping hairline.
            let early = pre_start_splash_frame(3100.0, handbrake, t);
            let early_line_u = smooth(100.0, 0.0, HEADER_LINE_SWEEP_MS);
            let early_line_x = t.header.max.x - t.header.width() * early_line_u;
            for op in &early {
                if let Paint::HeaderBrick { rect, .. } = op.paint {
                    assert!(
                        rect.min.x + 1e-3 >= early_line_x,
                        "header brick {rect:?} must not appear ahead of hairline x={early_line_x}"
                    );
                }
            }

            // Prompt fades in during 3200..3500 ms so it is already full brightness by mid-wipe.
            let prompt_in = pre_start_splash_frame(3350.0, handbrake, t);
            assert!(!prompt_in.iter().any(|op| op.paint == Paint::Group(WELCOME_LAYERS)));
            let msg_in =
                prompt_in.iter().find(|op| op.paint == Paint::Layer("pre-message")).unwrap();
            assert!(msg_in.opacity > 0.0 && msg_in.opacity < 1.0);
            let start_badge =
                prompt_in.iter().find(|op| op.paint == Paint::Layer("pre-start-badge")).unwrap();
            let start_text =
                prompt_in.iter().find(|op| op.paint == Paint::Layer("pre-start-text")).unwrap();
            assert_eq!(start_badge.opacity, start_text.opacity);

            // Mid-wipe (3650 ms): multi-shade non-overlapping header mosaic bricks and full-width
            // bright underline sweep across the top bar while the pre-start prompt is full brightness.
            let mid = pre_start_splash_frame(3650.0, handbrake, t);
            assert!(!mid.iter().any(|op| op.paint == Paint::Group(WELCOME_LAYERS)));
            assert!(mid.iter().any(|op| op.paint == PRE_BG_HEADER));
            let msg = mid.iter().find(|op| op.paint == Paint::Layer("pre-message")).unwrap();
            assert_eq!(msg.opacity, 1.0);
            let mid_shades: std::collections::HashSet<HeaderBrickShade> = mid
                .iter()
                .filter_map(|op| match op.paint {
                    Paint::HeaderBrick { shade, .. } => Some(shade),
                    _ => None,
                })
                .collect();
            assert_eq!(mid_shades.len(), 4, "mid-wipe must emit all 4 mosaic shades");
            let strip_bricks: Vec<Rect> = mid
                .iter()
                .filter_map(|op| match op.paint {
                    Paint::HeaderBrick { rect, .. } if rect.max.y < t.header.max.y => Some(rect),
                    _ => None,
                })
                .collect();
            for i in 0..strip_bricks.len() {
                for j in (i + 1)..strip_bricks.len() {
                    let overlap = strip_bricks[i].intersect(strip_bricks[j]);
                    assert!(
                        overlap.width() <= 1e-3,
                        "header mosaic bricks must not double-blend: {:?} vs {:?}",
                        strip_bricks[i],
                        strip_bricks[j]
                    );
                }
            }

            // Just before 4200 ms: all 10 header columns have reached full width and opacity 1.0
            // and all temporary header mosaic bricks/underline glow have cleared.
            let almost = pre_start_splash_frame(splash_ms - 1.0, handbrake, t);
            assert!(!almost.iter().any(|op| matches!(op.paint, Paint::HeaderBrick { .. })));
            let col_w = t.header.width() / HEADER_WIPE_COLS as f32;
            let finished_cols: Vec<&Op> =
                almost.iter().filter(|op| op.paint == PRE_BG_HEADER).collect();
            assert_eq!(finished_cols.len(), HEADER_WIPE_COLS);
            for op in finished_cols {
                assert_eq!(op.opacity, 1.0);
                let clip = op.clip.expect("header wipe slice must be clipped");
                assert!((clip.width() - col_w).abs() < 1e-3);
            }

            assert_eq!(
                pre_start_splash_frame(splash_ms, handbrake, t),
                steady_pre_start(handbrake)
            );
        }
    }

    #[test]
    fn self_test_schedule_covers_every_ramp_and_clears_bulbs_and_service_on_time() {
        assert_eq!(SELF_TEST_SCHEDULE.duration, std::time::Duration::from_millis(7200));
        for slot in SELF_TEST_SLOTS {
            for (a, b) in slot.fade_in.into_iter().chain(std::iter::once(slot.fade_out)) {
                assert!(
                    SELF_TEST_SCHEDULE.active.iter().any(|&(sa, sb)| sa <= a && b <= sb),
                    "SELF_TEST_SCHEDULE.active missing ramp ({a}, {b}) for {:?}",
                    slot.paint
                );
            }
        }

        let paints_at = |ms: f32| -> Vec<Paint> {
            let mut ops = Vec::new();
            apply_self_test(ms, &mut ops);
            ops.into_iter().map(|op| op.paint).collect()
        };
        assert_eq!(
            paints_at(0.0),
            [
                Paint::Group(TELL_TALES_GROUP),
                Paint::Recipe(MotionRecipe::SelfTest),
                Paint::Group(SHORT_BULBS_GROUP),
                Paint::Layer(COOLANT_BULB_LAYER),
            ]
        );
        assert_eq!(
            paints_at(2000.0),
            [
                Paint::Group(TELL_TALES_GROUP),
                Paint::Recipe(MotionRecipe::SelfTest),
                Paint::Group(SHORT_BULBS_GROUP),
                Paint::Layer(COOLANT_BULB_LAYER),
                Paint::Recipe(MotionRecipe::Service),
            ]
        );
        assert_eq!(
            paints_at(4000.0),
            [Paint::Layer(COOLANT_BULB_LAYER), Paint::Recipe(MotionRecipe::Service)]
        );
        assert_eq!(paints_at(6000.0), [Paint::Recipe(MotionRecipe::Service)]);
        assert!(paints_at(duration_ms(SELF_TEST_SCHEDULE.duration)).is_empty());
    }

    #[test]
    fn apply_self_test_hides_speed_unit_and_suppresses_duplicate_live_telltales() {
        let scene = Scene {
            telltales: Telltales { brake: true, blind_spot: true, door_open: true },
            ..Scene::default()
        };
        let base_cluster = || {
            let mut ops = steady_cluster(ClusterView::Navigation, scene, timing());
            ops.push(Op::layer("pre-parking-brake"));
            ops
        };

        // At 0 ms: bulbs suppress pre-parking-brake, cl-proximity & cl-brake while keeping cl-doors;
        // service not yet visible so speed-unit and speed-limit stay.
        let mut at_0 = base_cluster();
        apply_self_test(0.0, &mut at_0);
        assert!(!at_0.iter().any(|op| op.paint == Paint::Layer("pre-parking-brake")));
        assert!(!at_0.iter().any(|op| op.paint == Paint::Layer("cl-proximity")));
        assert!(!at_0.iter().any(|op| op.paint == Paint::Layer("cl-brake")));
        assert!(at_0.iter().any(|op| op.paint == Paint::Layer("cl-doors") && op.opacity == 1.0));
        assert!(at_0.iter().any(|op| op.paint == Paint::Layer("speed-unit") && op.opacity == 1.0));
        assert!(at_0.iter().any(|op| op.paint == Paint::Regulation && op.opacity == 1.0));
        assert!(at_0.iter().any(|op| op.paint == Paint::SpeedLimit && op.opacity == 1.0));

        // At 2050 ms (self-test peak): duplicate lamps, speed-unit & speed-limit sign hidden;
        // cl-doors stays lit.
        let mut at_peak = base_cluster();
        apply_self_test(2050.0, &mut at_peak);
        assert!(!at_peak.iter().any(|op| op.paint == Paint::Layer("pre-parking-brake")));
        assert!(!at_peak.iter().any(|op| op.paint == Paint::Layer("cl-proximity")));
        assert!(!at_peak.iter().any(|op| op.paint == Paint::Layer("cl-brake")));
        assert!(!at_peak.iter().any(|op| op.paint == Paint::Layer("speed-unit")));
        assert!(!at_peak.iter().any(|op| op.paint == Paint::Regulation));
        assert!(!at_peak.iter().any(|op| op.paint == Paint::SpeedLimit));
        assert!(at_peak.iter().any(|op| op.paint == Paint::Layer("cl-doors") && op.opacity == 1.0));

        // At 3225 ms (short-bulb fade-out midpoint): cl-proximity & cl-brake crossfade back in at 0.5.
        let mut at_fade = base_cluster();
        apply_self_test(3225.0, &mut at_fade);
        for id in ["cl-proximity", "cl-brake"] {
            let op = at_fade.iter().find(|op| op.paint == Paint::Layer(id)).unwrap();
            assert!((op.opacity - 0.5).abs() < 1e-4, "{id} opacity = {}", op.opacity);
        }

        // At 4000 ms (short bulbs clear, coolant + service remain): live telltales restored,
        // km/h & speed-limit sign still hidden.
        let mut at_4000 = base_cluster();
        apply_self_test(4000.0, &mut at_4000);
        assert!(
            at_4000.iter().any(|op| op.paint == Paint::Layer("cl-proximity") && op.opacity == 1.0)
        );
        assert!(at_4000.iter().any(|op| op.paint == Paint::Layer("cl-brake") && op.opacity == 1.0));
        assert!(at_4000.iter().any(|op| op.paint == Paint::Layer("cl-doors") && op.opacity == 1.0));
        assert!(!at_4000.iter().any(|op| op.paint == Paint::Layer("speed-unit")));
        assert!(!at_4000.iter().any(|op| op.paint == Paint::Regulation));
        assert!(!at_4000.iter().any(|op| op.paint == Paint::SpeedLimit));

        // At 7050 ms (service fade-out midpoint): speed units, regulation & speed-limit sign
        // crossfade in at 0.5.
        let mut at_7050 = base_cluster();
        apply_self_test(7050.0, &mut at_7050);
        for paint in [Paint::Layer("speed-unit"), Paint::Regulation, Paint::SpeedLimit] {
            let op = at_7050.iter().find(|op| op.paint == paint).unwrap();
            assert!((op.opacity - 0.5).abs() < 1e-4, "{paint:?} opacity = {}", op.opacity);
        }

        // At 7200 ms: everything restored to full opacity, zero self-test ops emitted.
        let mut at_end = base_cluster();
        apply_self_test(7200.0, &mut at_end);
        assert_eq!(at_end, base_cluster());
    }
}
