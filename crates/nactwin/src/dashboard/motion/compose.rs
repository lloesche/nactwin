//! Pure upper-panel frame composer: turns a cluster display state and elapsed animation times
//! into one ordered display list (`Vec<Op>`) in 2688 × 1512 scene coordinates.
//!
//! Every upper-panel state — asleep, pre-start, steady cluster in any MODE view, dark blackout
//! endpoint, MODE drawer, highlight glide/wrap, 6×10 mosaic view change, and ignition reveal —
//! emits ops through the same display-list primitives so the draw path carries zero per-animation
//! flags. Every animation start and end point emits the exact same display list as its steady
//! state.

use eframe::egui::{Rect, Vec2, pos2, vec2};
use nac_cluster::{PersonalConfig, PersonalWidget};
use nac_vuc::can::ClusterDisplayMode;

use super::personal;
use super::timing::{
    BrickColor, DRAWER_ROWS, LEFT_SWEEP_COLS, MOSAIC_COLS, Schedule, Timing, VIEW_COUNT, smooth,
};
use crate::dashboard::art::{MotionRecipe, PERSONAL_BACKGROUND};
use crate::dashboard::hatch::HatchCell;

/// Five selectable upper-cluster right-pane views in the MODE drawer's top-to-bottom order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum ClusterView {
    Anzeigen = 0,
    Minimal = 1,
    Personal = 2,
    #[default]
    Navigation = 3,
    Fahrhilfen = 4,
}

impl ClusterView {
    /// All five views in drawer order.
    pub const ALL: [ClusterView; VIEW_COUNT] = [
        ClusterView::Anzeigen,
        ClusterView::Minimal,
        ClusterView::Personal,
        ClusterView::Navigation,
        ClusterView::Fahrhilfen,
    ];

    /// Zero-based drawer row index (`0..5`).
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Converts a drawer row index (`0..5`) into a [`ClusterView`], wrapping modulo 5.
    pub const fn from_index(index: usize) -> Self {
        Self::ALL[index % VIEW_COUNT]
    }

    /// Whether this view shows the full left-pane gauge canvas, speed-tape graduations, and
    /// bottom-strip fuel gauge (every view except [`ClusterView::Minimal`]).
    pub const fn shows_full_gauges(self) -> bool {
        !matches!(self, ClusterView::Minimal)
    }

    /// Opacity factor for full-gauge layers in this steady view (`1.0` or `0.0` in `Minimal`).
    pub(super) const fn full_gauge_alpha(self) -> f32 {
        if self.shows_full_gauges() { 1.0 } else { 0.0 }
    }
}

/// Logical group of live cluster readings so each group can fade independently during ignition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReadingGroup {
    /// Outside temperature digits, audio/radio/phone icon + label (including `cl-radio` emblem)
    /// and clock.
    Header,
    /// Transmission gear indicator (`P`/`R`/`N`/`D`).
    Gear,
    /// Three 10 km/h speed-tape scale numbers.
    Scale,
    /// Digital speed digits.
    Speed,
    /// Trip distance and odometer digits (shared between pre-start and cluster).
    TripOdometer,
}

/// Semantic shade of a mosaic brick or underline highlight during the pre-start header wipe,
/// resolved dynamically in OKLCH from the active [`crate::dashboard::theme::ClusterPalette`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum HeaderBrickShade {
    /// Theme-tinted slate brick (pre-wave fill and dark mosaic contrast).
    Slate = 0,
    /// Medium header/accent-tinted mosaic brick.
    Mid = 1,
    /// Luminous lightened header-tinted mosaic brick.
    Bright = 2,
    /// Near-white accent-tinted specular highlight brick and wipe underline.
    Highlight = 3,
}

/// What one display-list operation paints.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Paint {
    /// One stationary artwork layer as a cached sprite.
    Layer(&'static str),
    /// A contiguous slice `start..end` of one artwork layer as a cached sprite (preserving each
    /// shape's original index for theme recolouring).
    LayerSlice { id: &'static str, start: usize, end: usize },
    /// One artwork layer shifted by `offset` in scene units (used by the MODE selection bar).
    TranslatedLayer { id: &'static str, offset: Vec2 },
    /// Multiple artwork layers composited into one cached sprite before applying opacity.
    Group(&'static [&'static str]),
    /// Named ordered layer recipe from `cluster-motion.json` composited into one cached sprite.
    Recipe(MotionRecipe),
    /// One backdrop layer and a named recipe composited into one cached sprite so crossfades never
    /// bleed the backdrop through the foreground layers.
    LayeredRecipe { backdrop: &'static str, recipe: MotionRecipe },
    /// Solid brick rectangle in one of the 8 shades (`brick-0..7`), pixel-snapped at draw time
    /// and overlaid with `cell`'s 45° diagonal hatch.
    Brick { color: BrickColor, rect: Rect, cell: HatchCell },
    /// Theme-derived mosaic brick or underline highlight for the pre-start header wipe,
    /// pixel-snapped at draw time.
    HeaderBrick { shade: HeaderBrickShade, rect: Rect },
    /// Pure-vector Citroën double-chevron emblem and `CITROËN` wordmark for the pre-start splash.
    CitroenLogo,
    /// `"Anzeigen"` right pane (`recipes.anzeigen`: trip card + moving vertical rev tape).
    Anzeigen,
    /// Bottom-strip fuel gauge (`recipes.fuel` with `fuel-fill` clipped to normalized fuel level).
    Fuel,
    /// The supplied vector layers for a Personal slot.
    PersonalWidget { widget: PersonalWidget, rect: Rect },
    /// Live LVDS2 navigation video texture in `rect` (cropped by the uploaded texture's mode).
    Feed { rect: Rect },
    /// CAN turn-by-turn guidance overlay in `rect` (when no live LVDS2 feed is present).
    Guidance { rect: Rect },
    /// Waiting notice shown in `Navigation` before the LVDS2 map feed or guidance arrives.
    NavigationWaiting,
    /// Circular road speed-limit sign in the fixed-instruments pane: numeric `0x1e9` limit when
    /// authorized, or the idle `cl-speed-limit` (`---`) layer when `speed_advisor` is enabled.
    SpeedLimit,
    /// Live lettering and icons for one cluster reading group.
    Readings(ReadingGroup),
}

/// What the upper panel was showing immediately before ignition switched on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RevealOrigin {
    /// Asleep (`UpperDisplay::Dark`): starts from the black `lvds-navigation` backdrop.
    Asleep,
    /// Pre-start screen at splash progress `splash_ms` (`0..=4200 ms`): `4200 ms` is the steady
    /// brake+START prompt; earlier values preserve the exact Citroën splash / header-wipe frame
    /// at the moment `START` was pressed so nothing pops or flashes on interruption.
    PreStart { splash_ms: f32 },
}

impl RevealOrigin {
    /// Steady pre-start prompt (splash complete).
    pub const STEADY_PRE_START: Self = Self::PreStart { splash_ms: PRE_START_SPLASH_MS as f32 };
}

/// One draw operation in scene coordinates (`2688 × 1512`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Op {
    pub paint: Paint,
    pub opacity: f32,
    pub clip: Option<Rect>,
}

impl Op {
    fn layer(id: &'static str) -> Self {
        Self::faded(Paint::Layer(id), 1.0)
    }

    fn faded(paint: Paint, opacity: f32) -> Self {
        Self { paint, opacity, clip: None }
    }

    pub(super) fn clipped(paint: Paint, opacity: f32, clip: Rect) -> Self {
        Self { paint, opacity, clip: Some(clip) }
    }
}

/// Live vehicle-state flags driving the cluster's modelled bottom-strip telltale layers.
///
/// Unmodelled `cockpit.json` indicator layers intentionally stay off:
/// - `cl-dipped-beam`: `NIGHT` (`0x036`) is fixed to `0`; headlamp state is not modelled.
/// - `cl-cruise`: steering-wheel cruise pod animates and logs only; engine ECU is not modelled.
/// - `cl-seatbelt`, `cl-seating`: seatbelt switches and rear seat occupancy are not modelled.
/// - `cl-passenger`: airbag key-switch / post-ignition timer is not modelled (`pre-passenger`
///   remains fixed pre-start artwork).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Telltales {
    /// Parking brake engaged (`Vehicle.handbrake`, CAN `0x128` `FRPK`).
    pub brake: bool,
    /// Blind-spot monitoring enabled (`Vehicle.aids.blind_spot`, CAN `0x227`).
    pub blind_spot: bool,
    /// Driver's door open (`Bsi::driver_door_open`).
    pub door_open: bool,
}

impl Telltales {
    const COUNT: usize = 3;

    /// Modelled bottom-strip telltale layers in `cockpit.json` `drawOrder`, paired with their
    /// live activation flags (visible across all lit views including `Minimal` and `Dark`
    /// blackout, sharing `cl-status-strip`'s `720..1000 ms` reveal window).
    const fn entries(self) -> [(&'static str, bool); Self::COUNT] {
        [("cl-proximity", self.blind_spot), ("cl-doors", self.door_open), ("cl-brake", self.brake)]
    }
}

/// Plain external facts the upper-panel composer needs for one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scene {
    /// Modelled telltale/indicator flags (`brake` also drives `pre-parking-brake` on pre-start).
    pub telltales: Telltales,
    /// Display mode of the currently uploaded LVDS2 video texture, if any.
    pub feed: Option<ClusterDisplayMode>,
    /// CAN turn-by-turn guidance has active content to show when no LVDS2 feed is present.
    pub guidance: bool,
    /// Active `[left, right]` widget pair for `ClusterView::Personal`.
    pub personal: [PersonalWidget; 2],
}

impl Default for Scene {
    fn default() -> Self {
        Self {
            telltales: Telltales::default(),
            feed: None,
            guidance: false,
            personal: PersonalConfig::DEFAULT_SLOTS,
        }
    }
}

/// One rendered instance of the MODE drawer's cyan selection bar (wraps use two bars).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SelectionBar {
    /// Row index in `0.0..=4.0` (may temporarily leave that range during a wrap).
    pub index: f32,
    /// Bar opacity multiplier (`0.0..=1.0`), multiplied with the drawer's selection fade.
    pub opacity: f32,
}

/// Horizontal direction of the 6×10 view-change mosaic sweep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SweepDirection {
    /// Moving down the drawer list (e.g. Navigation → Fahrhilfen): `j = c`, `direction = +1`.
    Forward,
    /// Moving up the drawer list (e.g. Fahrhilfen → Navigation): `j = 5 − c`, `direction = −1`.
    Reverse,
}

impl SweepDirection {
    /// Derives the sweep direction from the drawer order of `from` and `to`.
    pub const fn between(from: ClusterView, to: ClusterView) -> Self {
        if to.index() > from.index() { SweepDirection::Forward } else { SweepDirection::Reverse }
    }
}

/// Fade schedule for one reveal entry.
#[derive(Clone, Copy)]
enum Fade {
    In(f32, f32),
    Out(f32, f32),
}

impl Fade {
    fn eval(self, t: f32) -> f32 {
        match self {
            Fade::In(a, b) => smooth(t, a, b),
            Fade::Out(a, b) => 1.0 - smooth(t, a, b),
        }
    }
}

/// One cluster chrome or foreground slot with its visibility scope and ignition reveal window.
#[derive(Clone, Copy)]
struct ClusterSlot {
    paint: Paint,
    full_gauges_only: bool,
    reveal: Fade,
}

impl ClusterSlot {
    const fn always(paint: Paint, reveal: Fade) -> Self {
        Self { paint, full_gauges_only: false, reveal }
    }

    const fn full_gauges(paint: Paint, reveal: Fade) -> Self {
        Self { paint, full_gauges_only: true, reveal }
    }

    fn alpha(self, full_alpha: f32) -> f32 {
        if self.full_gauges_only { full_alpha } else { 1.0 }
    }
}

pub(in crate::dashboard) const ITEM_LAYERS: [&str; VIEW_COUNT] =
    ["item-0", "item-1", "item-2", "item-3", "item-4"];
const TELL_TALES_GROUP: &[&str] = &["tell-tales", "tell-service"];
/// Speed-tape graduation ticks and fixed red pointer drawn behind the three scale numerals.
pub(in crate::dashboard) const SPEED_SCALE_MARKS: &[&str] = &["speed-ticks", "speed-pointer"];
const STATIC_BACKDROPS: [&str; 10] = [
    "lvds-navigation",
    "pre-background",
    "cl-fixed-instruments",
    "left-tiles",
    "dark-left",
    "minimal-halo",
    "pane-night",
    "pane-divider",
    "dark-texture",
    "assist-texture",
];
/// `cl-fixed-instruments[0]` navy / chromatic left-pane backdrop beneath `left-tiles`.
const LEFT_BASE: Paint = Paint::LayerSlice { id: "cl-fixed-instruments", start: 0, end: 1 };
const SELECTION_LAYER: &str = "selection";
/// Pre-start placeholder digit layers replaced by live cluster font readings (`FieldId::Trip` and
/// `FieldId::Odometer`).
const PRE_START_PLACEHOLDERS: [&str; 2] = ["pre-trip", "pre-odometer"];

/// Fuel-gauge ignition reveal scissor (`[1650, 612, 55 + 280 * S(t, 1350, 1600), 50]`,
/// matching `Cluster-motion.md`).
const FUEL_SCISSOR_X: f32 = 1650.0;
const FUEL_SCISSOR_Y: f32 = 612.0;
const FUEL_SCISSOR_BASE_W: f32 = 55.0;
const FUEL_SCISSOR_SWEEP_W: f32 = 280.0;
const FUEL_SCISSOR_H: f32 = 50.0;
const FUEL_SCISSOR_START_MS: f32 = 1350.0;
const FUEL_SCISSOR_END_MS: f32 = 1600.0;

fn fuel_reveal_scissor(t_ms: f32) -> Option<Rect> {
    if t_ms >= FUEL_SCISSOR_END_MS {
        return None;
    }
    let width = FUEL_SCISSOR_BASE_W
        + FUEL_SCISSOR_SWEEP_W * smooth(t_ms, FUEL_SCISSOR_START_MS, FUEL_SCISSOR_END_MS);
    Some(Rect::from_min_size(pos2(FUEL_SCISSOR_X, FUEL_SCISSOR_Y), vec2(width, FUEL_SCISSOR_H)))
}

/// Header and bottom-strip chrome layers with their visibility scopes and ignition reveal windows.
const CLUSTER_CHROME: [ClusterSlot; 7] = [
    ClusterSlot::always(Paint::Layer("cl-header-art"), Fade::In(1450.0, 1800.0)),
    ClusterSlot::always(Paint::Layer("speed-degree"), Fade::In(1620.0, 1820.0)),
    ClusterSlot::always(Paint::Readings(ReadingGroup::Header), Fade::In(1620.0, 1820.0)),
    ClusterSlot::always(Paint::Layer("cl-status-strip"), Fade::In(720.0, 1000.0)),
    ClusterSlot::always(Paint::Layer("speed-trip-unit"), Fade::In(720.0, 1000.0)),
    ClusterSlot::always(Paint::Layer("speed-odo-unit"), Fade::In(720.0, 1000.0)),
    ClusterSlot::full_gauges(Paint::Fuel, Fade::In(1270.0, 1410.0)),
];

/// Left-pane foreground instruments drawn above the body sweep / backgrounds.
const CLUSTER_FOREGROUND: [ClusterSlot; 5] = [
    ClusterSlot::always(Paint::Readings(ReadingGroup::Gear), Fade::In(1400.0, 1580.0)),
    ClusterSlot::full_gauges(Paint::Group(SPEED_SCALE_MARKS), Fade::In(1770.0, 1980.0)),
    ClusterSlot::full_gauges(Paint::Readings(ReadingGroup::Scale), Fade::In(1770.0, 1980.0)),
    ClusterSlot::always(Paint::Layer("speed-unit"), Fade::In(1830.0, 2050.0)),
    ClusterSlot::always(Paint::Readings(ReadingGroup::Speed), Fade::In(1830.0, 2050.0)),
];

/// Base op count of [`cluster_frame`] outside the right-pane callback: chrome, bottom-strip
/// telltales, trip/odometer, up to four left-canvas layers during crossfade, speed limit,
/// `pane-night`, `pane-divider`, foreground.
const BASE_CLUSTER_OPS: usize =
    CLUSTER_CHROME.len() + CLUSTER_FOREGROUND.len() + Telltales::COUNT + 8;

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
/// fade-out windows. Validated against `Artwork::pre_start` by [`super::check`].
const PRE_START_LAYERS: [PreStartLayer; 8] = [
    PreStartLayer::perimeter("pre-passenger", false, Fade::Out(1450.0, 1800.0)),
    PreStartLayer::prompt("pre-pedals", Fade::Out(400.0, 670.0)),
    PreStartLayer::prompt("pre-message", Fade::Out(530.0, 800.0)),
    PreStartLayer::prompt("pre-start-badge", Fade::Out(400.0, 670.0)),
    PreStartLayer::prompt("pre-start-text", Fade::Out(400.0, 670.0)),
    PreStartLayer::perimeter("pre-parking-brake", true, Fade::Out(720.0, 1000.0)),
    PreStartLayer::perimeter("pre-trip-unit", false, Fade::Out(720.0, 1000.0)),
    PreStartLayer::perimeter("pre-odometer-unit", false, Fade::Out(720.0, 1000.0)),
];

/// Static hold of the Citroën welcome splash before the header wipe begins (`3.0 s`).
const PRE_START_SPLASH_HOLD_MS: u32 = 3000;
/// Duration of the header brick wipe phase after the static logo hold (`1.2 s`).
const HEADER_WIPE_DURATION_MS: u32 = 1200;
/// Total duration of the pre-start Citroën splash (`3.0 s` hold + `1.2 s` header brick wipe).
const PRE_START_SPLASH_MS: u32 = PRE_START_SPLASH_HOLD_MS + HEADER_WIPE_DURATION_MS;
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

/// One ignition self-test layer or recipe group from `cluster-motion.json` with its optional
/// fade-in and fade-out millisecond windows relative to `START` (`0..7200 ms`).
#[derive(Clone, Copy)]
struct SelfTestSlot {
    paint: Paint,
    fade_in: Option<(u32, u32)>,
    fade_out: (u32, u32),
}

/// Ignition bulb-check lamps and oil/service status card timed from real-car startup footage.
const SELF_TEST_SLOTS: [SelfTestSlot; 4] = [
    SelfTestSlot { paint: Paint::Group(TELL_TALES_GROUP), fade_in: None, fade_out: (3150, 3300) },
    SelfTestSlot {
        paint: Paint::Recipe(MotionRecipe::SelfTest),
        fade_in: None,
        fade_out: (3150, 3300),
    },
    SelfTestSlot { paint: Paint::Layer("coolant"), fade_in: None, fade_out: (5350, 5500) },
    SelfTestSlot {
        paint: Paint::Recipe(MotionRecipe::Service),
        fade_in: Some((900, 1150)),
        fade_out: (6900, 7200),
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

/// Every artwork layer ID that the upper-panel composer can emit, checked by [`super::check`].
pub fn required_layers() -> impl Iterator<Item = &'static str> {
    let slots = CLUSTER_CHROME
        .iter()
        .chain(&CLUSTER_FOREGROUND)
        .flat_map(|slot| match &slot.paint {
            Paint::Layer(id) => std::slice::from_ref(id),
            Paint::Group(ids) => *ids,
            _ => &[],
        })
        .copied();
    let telltales = Telltales::default().entries().into_iter().map(|(layer, _)| layer);
    let pre_start = PRE_START_LAYERS.iter().map(|entry| entry.id);
    let self_test = SELF_TEST_SLOTS
        .iter()
        .flat_map(|slot| match &slot.paint {
            Paint::Layer(id) => std::slice::from_ref(id),
            Paint::Group(ids) => *ids,
            _ => &[],
        })
        .copied();
    STATIC_BACKDROPS
        .into_iter()
        .chain([SELECTION_LAYER, "personal-divider", "cl-speed-limit"])
        .chain(ITEM_LAYERS)
        .chain(PERSONAL_BACKGROUND)
        .chain(slots)
        .chain(telltales)
        .chain(pre_start)
        .chain(self_test)
}

/// Validates that `pre-start.json`'s `drawOrder` (minus the two font-replaced digit placeholders)
/// matches `PRE_START_LAYERS` in membership and exact paint order.
pub fn check_pre_start_order(draw_order: &[String]) -> Result<(), String> {
    let actual: Vec<&str> = draw_order
        .iter()
        .map(String::as_str)
        .filter(|id| !PRE_START_PLACEHOLDERS.contains(id))
        .collect();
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

/// Display list for the asleep upper panel (`UpperDisplay::Dark`): only the black map slot.
pub fn steady_asleep() -> Vec<Op> {
    vec![Op::layer("lvds-navigation")]
}

/// Emits the pre-start layers in `pre-start.json` order, inserting [`Paint::CitroenLogo`] in the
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
            push_faded(ops, Paint::CitroenLogo, logo_alpha);
            logo_inserted = true;
        }
        if !entry.needs_handbrake || handbrake {
            push_faded(ops, Paint::Layer(entry.id), alpha_for(entry));
        }
    }
}

/// Display list for the steady pre-start prompt (`UpperDisplay::PreStart`).
pub fn steady_pre_start(handbrake: bool) -> Vec<Op> {
    let mut ops = Vec::with_capacity(9);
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
/// [`reveal_frame`] (`RevealOrigin::PreStart { splash_ms: t_ms }`, `0.0`) for every `t_ms`.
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

/// Display list for the steady lit cluster in `view` (no reveal or view change in progress).
pub fn steady_cluster(view: ClusterView, scene: Scene, timing: &Timing) -> Vec<Op> {
    cluster_frame(4, view.full_gauge_alpha(), scene.telltales, |ops| {
        push_view_content(view, scene, 1.0, timing.pane, ops)
    })
}

/// Display list for the 250 ms Personal-slot dissolve from `from` to `to` at `progress` (`0..=1`).
pub(super) fn personal_dissolve_frame(
    from: Scene,
    to: Scene,
    progress: f32,
    timing: &Timing,
) -> Vec<Op> {
    cluster_frame(6, ClusterView::Personal.full_gauge_alpha(), to.telltales, |ops| {
        personal::dissolve(from, to, progress, timing.pane, ops)
    })
}

/// Display list for the 1050 ms mosaic view change from `from` to `to` at elapsed `t_ms`.
pub fn view_change_frame(
    from: ClusterView,
    to: ClusterView,
    t_ms: f32,
    scene: Scene,
    timing: &Timing,
) -> Vec<Op> {
    let alpha_out = 1.0 - smooth(t_ms, 145.0, 475.0);
    let alpha_in = smooth(t_ms, 530.0, 900.0);
    let full_alpha = match (from.shows_full_gauges(), to.shows_full_gauges()) {
        (true, true) => 1.0,
        (false, false) => 0.0,
        (true, false) => alpha_out,
        (false, true) => alpha_in,
    };
    cluster_frame(68, full_alpha, scene.telltales, |ops| {
        if alpha_out > 0.0 {
            push_view_content(from, scene, alpha_out, timing.pane, ops);
        }
        if alpha_in > 0.0 {
            push_view_content(to, scene, alpha_in, timing.pane, ops);
        }
        mosaic_pass(t_ms, SweepDirection::between(from, to), timing, ops);
    })
}

/// Display list for the 1050 ms staggered mosaic brick wipe played when the cluster switches colour
/// theme while keeping `view` active.
pub fn theme_change_frame(view: ClusterView, t_ms: f32, scene: Scene, timing: &Timing) -> Vec<Op> {
    cluster_frame(64, view.full_gauge_alpha(), scene.telltales, |ops| {
        push_view_content(view, scene, 1.0, timing.pane, ops);
        mosaic_pass(t_ms, SweepDirection::Forward, timing, ops);
    })
}

/// Emits the left gauge canvas (`cl-fixed-instruments[0]` + hatched `left-tiles` for full views,
/// `dark-left` + `minimal-halo` for `Minimal`, or a crossfade while transitioning between them).
fn push_left_canvas(full_alpha: f32, reveal_alpha: f32, ops: &mut Vec<Op>) {
    if full_alpha < 1.0 {
        push_faded(ops, Paint::Layer("dark-left"), reveal_alpha);
        push_faded(ops, Paint::Layer("minimal-halo"), (1.0 - full_alpha) * reveal_alpha);
    }
    let left_alpha = full_alpha * reveal_alpha;
    push_faded(ops, LEFT_BASE, left_alpha);
    push_faded(ops, Paint::Layer("left-tiles"), left_alpha);
}

/// Emits every active modelled bottom-strip telltale layer at `opacity`.
fn push_status_telltales(telltales: Telltales, opacity: f32, ops: &mut Vec<Op>) {
    for (layer, active) in telltales.entries() {
        if active {
            push_faded(ops, Paint::Layer(layer), opacity);
        }
    }
}

fn cluster_frame(
    right_pane_capacity: usize,
    full_alpha: f32,
    telltales: Telltales,
    right_pane: impl FnOnce(&mut Vec<Op>),
) -> Vec<Op> {
    let mut ops = Vec::with_capacity(BASE_CLUSTER_OPS + right_pane_capacity);
    for slot in CLUSTER_CHROME {
        push_faded(&mut ops, slot.paint, slot.alpha(full_alpha));
    }
    push_status_telltales(telltales, 1.0, &mut ops);
    ops.push(Op::faded(Paint::Readings(ReadingGroup::TripOdometer), 1.0));
    push_left_canvas(full_alpha, 1.0, &mut ops);
    ops.push(Op::faded(Paint::SpeedLimit, 1.0));
    ops.push(Op::layer("pane-night"));
    right_pane(&mut ops);
    push_faded(&mut ops, Paint::Layer("pane-divider"), full_alpha);
    for slot in CLUSTER_FOREGROUND {
        push_faded(&mut ops, slot.paint, slot.alpha(full_alpha));
    }
    ops
}

/// Display list for the 2050 ms ignition reveal at elapsed `t_ms`.
///
/// Matches [`steady_pre_start`] / [`pre_start_splash_frame`] / [`steady_asleep`] at `t_ms = 0.0`
/// and [`steady_cluster`] at `t_ms = 2050.0`.
pub fn reveal_frame(
    origin: RevealOrigin,
    t_ms: f32,
    view: ClusterView,
    scene: Scene,
    timing: &Timing,
) -> Vec<Op> {
    let full_alpha = view.full_gauge_alpha();
    let mut ops = Vec::with_capacity(120);
    match origin {
        RevealOrigin::PreStart { splash_ms } => {
            // All four covering cluster regions (`cl-header-art`, `cl-status-strip`,
            // `cl-fixed-instruments`/`dark-left`, `pane-night`) are opaque by 1870 ms, so drop the
            // occluded pre-start backdrop once covered.
            if t_ms < 1870.0 {
                push_splash_backdrop(splash_ms, timing, &mut ops);
            }
            let (logo0, prompt0) = splash_center_alphas(splash_ms);
            let logo_alpha = logo0 * Fade::Out(0.0, 400.0).eval(t_ms);
            push_pre_start_layers(
                scene.telltales.brake,
                logo_alpha,
                |entry| {
                    let base = if entry.role == PreStartRole::Prompt { prompt0 } else { 1.0 };
                    base * entry.reveal.eval(t_ms)
                },
                &mut ops,
            );
        }
        RevealOrigin::Asleep => {
            if t_ms < 1570.0 {
                // Waking from asleep (`UpperDisplay::Dark`): keep the black map slot until
                // `pane-night` reaches full opacity at 1570 ms.
                ops.push(Op::layer("lvds-navigation"));
            }
        }
    }

    for slot in CLUSTER_CHROME {
        let alpha = slot.alpha(full_alpha) * slot.reveal.eval(t_ms);
        if slot.paint == Paint::Fuel
            && let Some(scissor) = fuel_reveal_scissor(t_ms)
        {
            push_clipped(&mut ops, slot.paint, alpha, scissor);
        } else {
            push_faded(&mut ops, slot.paint, alpha);
        }
    }
    push_status_telltales(scene.telltales, Fade::In(720.0, 1000.0).eval(t_ms), &mut ops);
    let trip_alpha = match origin {
        RevealOrigin::PreStart { .. } => 1.0,
        RevealOrigin::Asleep => Fade::In(720.0, 1000.0).eval(t_ms),
    };
    push_faded(&mut ops, Paint::Readings(ReadingGroup::TripOdometer), trip_alpha);

    sweep_pass(t_ms, timing, &mut ops);

    let left_alpha = Fade::In(1630.0, 1870.0).eval(t_ms);
    push_left_canvas(full_alpha, left_alpha, &mut ops);
    push_faded(&mut ops, Paint::SpeedLimit, left_alpha);
    push_faded(&mut ops, Paint::Layer("pane-night"), Fade::In(1290.0, 1570.0).eval(t_ms));
    push_reveal_view_content(view, scene, t_ms, timing.pane, &mut ops);
    push_faded(&mut ops, Paint::Layer("pane-divider"), full_alpha * left_alpha);

    for slot in CLUSTER_FOREGROUND {
        push_faded(&mut ops, slot.paint, slot.alpha(full_alpha) * slot.reveal.eval(t_ms));
    }
    ops
}

/// Appends the ignition self-test bulb-check lamps (`tell-tales`, `recipes.self-test`, `coolant`)
/// and lower-left oil-level / service status lines (`recipes.service`) for elapsed `t_ms` after
/// `START`.
pub fn self_test_pass(t_ms: f32, out: &mut Vec<Op>) {
    for slot in SELF_TEST_SLOTS {
        let alpha_in = slot.fade_in.map_or(1.0, |(a, b)| smooth(t_ms, a as f32, b as f32));
        let alpha_out = 1.0 - smooth(t_ms, slot.fade_out.0 as f32, slot.fade_out.1 as f32);
        push_faded(out, slot.paint, alpha_in * alpha_out);
    }
}

/// Appends the MODE drawer pass for progress `u` (`0.0..=drawerMs.last`), active `bars`, and
/// direction (`closing`). Emits nothing when `u <= 0.0`.
pub fn drawer_pass(
    u: f32,
    bars: &[SelectionBar],
    closing: bool,
    timing: &Timing,
    out: &mut Vec<Op>,
) {
    if u <= 0.0 {
        return;
    }
    let clip = timing.drawer;
    let right_edge = clip.max.x;
    let brick_w = timing.brick_width();
    let brick_h = timing.brick_height();
    for r in 0..DRAWER_ROWS {
        let y = clip.min.y + brick_h * r as f32;
        let left_progress = timing.left_progress[r].sample(u);
        let left_x = right_edge - 2.0 * brick_w * left_progress;
        if left_x < right_edge {
            let rect = Rect::from_min_size(pos2(left_x, y), vec2(brick_w, brick_h));
            out.push(Op::clipped(
                Paint::Brick { color: timing.drawer_colors[r][0], rect, cell: HatchCell::Right },
                1.0,
                clip,
            ));
        }

        let delay = timing.right_delay[r];
        let right_progress = smooth(u, delay, delay + 355.0);
        let right_x = right_edge - brick_w * right_progress;
        if right_x < right_edge {
            let rect = Rect::from_min_size(pos2(right_x, y), vec2(brick_w, brick_h));
            out.push(Op::clipped(
                Paint::Brick { color: timing.drawer_colors[r][1], rect, cell: HatchCell::Right },
                1.0,
                clip,
            ));
        }
    }

    let sel_fade = if closing { smooth(u, 300.0, 470.0) } else { smooth(u, 170.0, 270.0) };
    for bar in bars {
        let alpha = sel_fade * bar.opacity;
        if alpha > 0.0 {
            out.push(Op::clipped(
                Paint::TranslatedLayer {
                    id: SELECTION_LAYER,
                    offset: vec2(0.0, brick_h * bar.index),
                },
                alpha,
                clip,
            ));
        }
    }

    let label_alpha = if closing { smooth(u, 270.0, 500.0) } else { smooth(u, 0.0, 130.0) };
    if label_alpha > 0.0 {
        for layer in ITEM_LAYERS {
            out.push(Op::clipped(Paint::Layer(layer), label_alpha, clip));
        }
    }
}

/// Computes the two selection bars for a wrap animation at elapsed `t_ms`.
///
/// `reverse == false` wraps from `Anzeigen` (0) upward to `Fahrhilfen` (4); `reverse == true`
/// mirrors indices around 2 to wrap from `Fahrhilfen` (4) downward to `Anzeigen` (0).
pub fn wrap_bars(t_ms: f32, reverse: bool, timing: &Timing) -> [SelectionBar; 2] {
    let g1 = timing.glide.sample(t_ms);
    let g2 = timing.glide.sample(t_ms - 66.0);
    let cross = smooth(t_ms, 33.0, 66.0);
    let (idx1, idx2) =
        if !reverse { (-2.0 * g1, 6.0 - 2.0 * g2) } else { (4.0 + 2.0 * g1, -2.0 + 2.0 * g2) };
    [
        SelectionBar { index: idx1, opacity: 1.0 - cross },
        SelectionBar { index: idx2, opacity: cross },
    ]
}

/// Appends the 6×10 mosaic tile pass for a view switch at elapsed `t_ms`.
pub fn mosaic_pass(t_ms: f32, direction: SweepDirection, timing: &Timing, out: &mut Vec<Op>) {
    let dir = match direction {
        SweepDirection::Forward => 1.0,
        SweepDirection::Reverse => -1.0,
    };
    let pane = timing.pane;
    let brick_w = timing.brick_width();
    let brick_h = timing.brick_height();
    let cols = MOSAIC_COLS as f32;
    for r in 0..DRAWER_ROWS {
        let y = pane.min.y + brick_h * r as f32;
        for c in 0..MOSAIC_COLS {
            let u = t_ms - timing.delay_ms[r][c];
            let alpha = smooth(u, 0.0, 130.0) * (1.0 - smooth(u, 520.0, 927.0));
            if alpha <= 0.0 {
                continue;
            }
            let j = match direction {
                SweepDirection::Forward => c as f32,
                SweepDirection::Reverse => (MOSAIC_COLS - 1 - c) as f32,
            };
            let dx = dir
                * brick_w
                * ((cols - j) * (1.0 - smooth(u, 0.0, 390.0))
                    - (j + 1.0) * smooth(u, 425.0, 927.0));
            let x = pane.min.x + brick_w * c as f32 + dx;
            let rect = Rect::from_min_size(pos2(x, y), vec2(brick_w, brick_h));
            if rect.max.x > pane.min.x && rect.min.x < pane.max.x {
                out.push(Op::clipped(
                    Paint::Brick { color: timing.tile_colors[r][c], rect, cell: HatchCell::Right },
                    alpha,
                    pane,
                ));
            }
        }
    }
}

/// Appends the 10×10 ignition brick sweep across the whole cluster body (`timing.body`).
///
/// Skipped once `t_ms >= 1870.0` because `cl-fixed-instruments`/`dark-left` and `pane-night`
/// above it are both 100 % opaque by that time.
pub fn sweep_pass(t_ms: f32, timing: &Timing, out: &mut Vec<Op>) {
    if t_ms >= 1870.0 {
        return;
    }
    let body = timing.body;
    let split_x = timing.pane.min.x;
    let left_w = timing.left_sweep_width();
    let right_w = timing.brick_width();
    let brick_h = timing.brick_height();
    let total_cols = LEFT_SWEEP_COLS + MOSAIC_COLS;
    for c in 0..total_cols {
        let (width, x_base, cell) = if c < LEFT_SWEEP_COLS {
            (left_w, split_x - (LEFT_SWEEP_COLS - c) as f32 * left_w, HatchCell::Left)
        } else {
            (right_w, split_x + (c - LEFT_SWEEP_COLS) as f32 * right_w, HatchCell::Right)
        };
        for r in 0..DRAWER_ROWS {
            let delay = if c < 2 && r >= 6 {
                65.0 + (DRAWER_ROWS - 1 - r) as f32 * 56.0
            } else {
                800.0 + 85.0 * (total_cols - 1 - c) as f32
            };
            let u = t_ms - timing.wake_offsets[r] - delay;
            let alpha = smooth(u, 0.0, 220.0);
            if alpha <= 0.0 {
                continue;
            }
            let x = x_base + width * (1.0 - smooth(u, 0.0, 290.0));
            let y = body.min.y + brick_h * r as f32;
            let rect = Rect::from_min_size(pos2(x, y), vec2(width, brick_h));
            if rect.max.x > body.min.x && rect.min.x < body.max.x {
                out.push(Op::clipped(
                    Paint::Brick { color: timing.tile_colors[r][c % MOSAIC_COLS], rect, cell },
                    alpha,
                    body,
                ));
            }
        }
    }
}

fn push_faded(ops: &mut Vec<Op>, paint: Paint, opacity: f32) {
    if opacity > 0.0 {
        ops.push(Op::faded(paint, opacity));
    }
}

pub(super) fn push_clipped(ops: &mut Vec<Op>, paint: Paint, opacity: f32, clip: Rect) {
    if opacity > 0.0 {
        ops.push(Op::clipped(paint, opacity, clip));
    }
}

fn push_pane(
    view: ClusterView,
    scene: Scene,
    tex_alpha: f32,
    road_alpha: f32,
    pane: Rect,
    ops: &mut Vec<Op>,
) {
    match view {
        ClusterView::Anzeigen => push_clipped(ops, Paint::Anzeigen, tex_alpha, pane),
        ClusterView::Personal => personal::push_content(scene, tex_alpha, road_alpha, pane, ops),
        ClusterView::Navigation if scene.feed == Some(ClusterDisplayMode::FullScreen) => {
            push_clipped(ops, Paint::Feed { rect: pane }, road_alpha, pane);
        }
        ClusterView::Navigation if scene.guidance => {
            push_clipped(ops, Paint::Guidance { rect: pane }, road_alpha, pane);
        }
        ClusterView::Navigation => {
            push_clipped(ops, Paint::Group(&PERSONAL_BACKGROUND), tex_alpha, pane);
            push_clipped(ops, Paint::NavigationWaiting, road_alpha, pane);
        }
        ClusterView::Fahrhilfen if tex_alpha == road_alpha => {
            push_clipped(
                ops,
                Paint::LayeredRecipe { backdrop: "assist-texture", recipe: MotionRecipe::Assist },
                tex_alpha,
                pane,
            );
        }
        ClusterView::Fahrhilfen => {
            push_clipped(ops, Paint::Layer("assist-texture"), tex_alpha, pane);
            push_clipped(ops, Paint::Recipe(MotionRecipe::Assist), road_alpha, pane);
        }
        ClusterView::Minimal => {
            push_clipped(ops, Paint::Layer("dark-texture"), tex_alpha, pane);
        }
    }
}

fn push_view_content(view: ClusterView, scene: Scene, opacity: f32, pane: Rect, ops: &mut Vec<Op>) {
    if opacity > 0.0 {
        push_pane(view, scene, opacity, opacity, pane, ops);
    }
}

fn push_reveal_view_content(
    view: ClusterView,
    scene: Scene,
    t_ms: f32,
    pane: Rect,
    ops: &mut Vec<Op>,
) {
    let tex_alpha = Fade::In(1390.0, 1640.0).eval(t_ms);
    let road_alpha = Fade::In(1480.0, 1800.0).eval(t_ms);
    push_pane(view, scene, tex_alpha, road_alpha, pane, ops);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::art::artwork;
    use crate::dashboard::motion::timing::{CHANGE_DURATION, REVEAL_DURATION, duration_ms};

    fn timing() -> &'static Timing {
        &artwork().motion_timing
    }

    #[test]
    fn drawer_bricks_land_at_exact_endpoints_and_row_6_leads() {
        let t = timing();
        let w = t.brick_width();
        let h = t.brick_height();
        let bars = [SelectionBar { index: 3.0, opacity: 1.0 }];

        // At u = 0 nothing is emitted.
        let mut at_zero = Vec::new();
        drawer_pass(0.0, &bars, false, t, &mut at_zero);
        assert!(at_zero.is_empty());

        // At drawer end (770 ms): every row has left brick at 2500-2W, right brick at 2500-W.
        let mut at_end = Vec::new();
        drawer_pass(duration_ms(t.drawer_duration()), &bars, false, t, &mut at_end);
        let bricks: Vec<(BrickColor, Rect)> = at_end
            .iter()
            .filter_map(|op| match op.paint {
                Paint::Brick { color, rect, cell: HatchCell::Right } => Some((color, rect)),
                _ => None,
            })
            .collect();
        assert_eq!(bricks.len(), DRAWER_ROWS * 2);
        for r in 0..DRAWER_ROWS {
            let (lc, lr) = bricks[2 * r];
            let (rc, rr) = bricks[2 * r + 1];
            assert_eq!(lc, t.drawer_colors[r][0]);
            assert_eq!(rc, t.drawer_colors[r][1]);
            assert!((lr.min.x - (t.drawer.max.x - 2.0 * w)).abs() < 1e-3);
            assert!((rr.min.x - (t.drawer.max.x - w)).abs() < 1e-3);
            assert!((lr.min.y - (t.drawer.min.y + h * r as f32)).abs() < 1e-3);
            assert!((rr.min.y - lr.min.y).abs() < 1e-3);
        }

        // At u = 100 ms: row 6 leads every other row (furthest left).
        let mut mid = Vec::new();
        drawer_pass(100.0, &bars, false, t, &mut mid);
        let row_min_x = |row: usize| -> f32 {
            let y = t.drawer.min.y + h * row as f32;
            mid.iter()
                .filter_map(|op| match op.paint {
                    Paint::Brick { rect, .. } if (rect.min.y - y).abs() < 0.1 => Some(rect.min.x),
                    _ => None,
                })
                .fold(f32::INFINITY, f32::min)
        };
        let row6 = row_min_x(6);
        for other in (0..DRAWER_ROWS).filter(|&r| r != 6) {
            assert!(row6 < row_min_x(other), "row 6 ({row6}) must lead row {other}");
        }
    }

    #[test]
    fn mosaic_tile_rests_at_grid_and_clears_by_1050_ms() {
        let t = timing();
        let w = t.brick_width();
        let h = t.brick_height();

        // At t = 0: no tile has started fading in yet.
        let mut at_zero = Vec::new();
        mosaic_pass(0.0, SweepDirection::Forward, t, &mut at_zero);
        assert!(at_zero.is_empty());

        // At t = 35 ms (35 ms after tile (6, 0)'s delay 0): verify its exact x and opacity.
        let mut early = Vec::new();
        mosaic_pass(35.0, SweepDirection::Forward, t, &mut early);
        let row6_y = t.pane.min.y + 6.0 * h;
        let tile35 = early
            .iter()
            .find(|op| match op.paint {
                Paint::Brick { color, rect, cell: HatchCell::Right } => {
                    color == t.tile_colors[6][0] && (rect.min.y - row6_y).abs() < 0.1
                }
                _ => false,
            })
            .expect("tile (6, 0) must have entered the right pane by 35 ms");
        let expected_x_35 = t.pane.min.x + w * 6.0 * (1.0 - smooth(35.0, 0.0, 390.0));
        let expected_alpha_35 = smooth(35.0, 0.0, 130.0);
        let Paint::Brick { rect: rect_35, .. } = tile35.paint else { unreachable!() };
        assert!((rect_35.min.x - expected_x_35).abs() < 1e-2);
        assert!((tile35.opacity - expected_alpha_35).abs() < 1e-5);

        // Tile (6, 0) has delay 0 ms: at t = 400 ms (inside the 390..425 rest window), it lands
        // at column 0 (`pane.min.x`) with full opacity.
        let mut rest = Vec::new();
        mosaic_pass(400.0, SweepDirection::Forward, t, &mut rest);
        let tile60 = rest
            .iter()
            .find(|op| match op.paint {
                Paint::Brick { rect, .. } => (rect.min.y - row6_y).abs() < 0.1,
                _ => false,
            })
            .expect("row 6 col 0 must be present at t=400");
        let Paint::Brick { color, rect, cell } = tile60.paint else { unreachable!() };
        assert_eq!(color, t.tile_colors[6][0]);
        assert_eq!(cell, HatchCell::Right);
        assert!((rect.min.x - t.pane.min.x).abs() < 1e-3);
        assert!((tile60.opacity - 1.0).abs() < 1e-5);

        // At t = 1050 ms: every brick has faded out in both directions.
        for dir in [SweepDirection::Forward, SweepDirection::Reverse] {
            let mut end = Vec::new();
            mosaic_pass(duration_ms(CHANGE_DURATION), dir, t, &mut end);
            assert!(end.is_empty(), "{dir:?} still had bricks at 1050 ms");
        }
    }

    #[test]
    fn sweep_bricks_use_left_and_right_widths_and_match_spec_formula() {
        let t = timing();
        let left_w = t.left_sweep_width();
        let right_w = t.brick_width();
        let h = t.brick_height();

        // Column 0, row 9: c < 2 && r >= 6 => delay = 65, wake_offsets[9] = 22 => start 87 ms.
        let t_sample = 200.0;
        let mut ops = Vec::new();
        sweep_pass(t_sample, t, &mut ops);
        let u = t_sample - t.wake_offsets[9] - 65.0;
        let expected_x = (t.pane.min.x - LEFT_SWEEP_COLS as f32 * left_w)
            + left_w * (1.0 - smooth(u, 0.0, 290.0));
        let expected_alpha = smooth(u, 0.0, 220.0);
        let brick = ops
            .iter()
            .find(|op| match op.paint {
                Paint::Brick { rect, .. } => {
                    (rect.min.y - (t.body.min.y + 9.0 * h)).abs() < 0.1
                        && (rect.min.x - expected_x).abs() < 0.5
                }
                _ => false,
            })
            .expect("sweep brick (c=0, r=9) must be present at t=200");
        let Paint::Brick { rect, color, cell } = brick.paint else { unreachable!() };
        assert_eq!(color, t.tile_colors[9][0]);
        assert_eq!(cell, HatchCell::Left);
        assert!((rect.width() - left_w).abs() < 1e-3);
        assert!((brick.opacity - expected_alpha).abs() < 1e-5);

        // Right-side column (c = 9, r = 5): delay = 800, wake_offsets[5] = 0 => starts at 800 ms.
        let mut right_ops = Vec::new();
        sweep_pass(950.0, t, &mut right_ops);
        let u_r = 950.0 - 800.0;
        let expected_xr =
            (t.pane.min.x + 5.0 * right_w) + right_w * (1.0 - smooth(u_r, 0.0, 290.0));
        let right_brick = right_ops
            .iter()
            .find(|op| match op.paint {
                Paint::Brick { rect, .. } => {
                    (rect.min.y - (t.body.min.y + 5.0 * h)).abs() < 0.1
                        && (rect.min.x - expected_xr).abs() < 0.5
                }
                _ => false,
            })
            .expect("sweep brick (c=9, r=5) must be present at t=950");
        let Paint::Brick { rect: rrect, cell: rcell, .. } = right_brick.paint else {
            unreachable!()
        };
        assert_eq!(rcell, HatchCell::Right);
        assert!((rrect.width() - right_w).abs() < 1e-3);
        assert!((right_brick.opacity - smooth(u_r, 0.0, 220.0)).abs() < 1e-5);
    }

    #[test]
    fn wrap_bars_hit_exact_indices_and_opacities_in_both_directions() {
        let t = timing();
        let wrap_ms = duration_ms(t.wrap_duration());

        // Forward wrap: Anzeigen (0) -> Fahrhilfen (4).
        let f0 = wrap_bars(0.0, false, t);
        assert_eq!(f0[0], SelectionBar { index: 0.0, opacity: 1.0 });
        assert_eq!(f0[1].opacity, 0.0);

        let f66 = wrap_bars(66.0, false, t);
        assert!((f66[0].index - (-0.64)).abs() < 1e-4);
        assert_eq!(f66[0].opacity, 0.0);
        assert!((f66[1].index - 6.0).abs() < 1e-4);
        assert_eq!(f66[1].opacity, 1.0);

        let f249 = wrap_bars(wrap_ms, false, t);
        assert_eq!(f249[0].opacity, 0.0);
        assert!((f249[1].index - 4.0).abs() < 1e-4);
        assert_eq!(f249[1].opacity, 1.0);

        // Reverse wrap: Fahrhilfen (4) -> Anzeigen (0), mirrored around index 2.
        let r0 = wrap_bars(0.0, true, t);
        assert_eq!(r0[0], SelectionBar { index: 4.0, opacity: 1.0 });
        assert_eq!(r0[1].opacity, 0.0);

        let r66 = wrap_bars(66.0, true, t);
        assert!((r66[0].index - 4.64).abs() < 1e-4);
        assert_eq!(r66[0].opacity, 0.0);
        assert!((r66[1].index - (-2.0)).abs() < 1e-4);
        assert_eq!(r66[1].opacity, 1.0);

        let r249 = wrap_bars(wrap_ms, true, t);
        assert_eq!(r249[0].opacity, 0.0);
        assert!(r249[1].index.abs() < 1e-4);
        assert_eq!(r249[1].opacity, 1.0);
    }

    #[test]
    fn pre_start_order_check_catches_reordering_or_missing_layers() {
        let art = artwork();
        assert!(check_pre_start_order(&art.pre_start).is_ok());

        let mut reordered = art.pre_start.clone();
        reordered.swap(1, 2);
        assert!(check_pre_start_order(&reordered).is_err());

        let mut extra = art.pre_start.clone();
        extra.push("pre-extra".to_owned());
        assert!(check_pre_start_order(&extra).is_err());
    }

    #[test]
    fn every_animation_endpoint_equals_its_steady_display_list() {
        let t = timing();
        let reveal_ms = duration_ms(REVEAL_DURATION);
        let change_ms = duration_ms(CHANGE_DURATION);
        let all_telltales = Telltales { brake: true, blind_spot: true, door_open: true };
        for scene in [
            Scene { telltales: all_telltales, feed: None, guidance: false, ..Scene::default() },
            Scene {
                telltales: Telltales { brake: true, ..Telltales::default() },
                feed: None,
                guidance: false,
                ..Scene::default()
            },
            Scene {
                telltales: Telltales::default(),
                feed: Some(ClusterDisplayMode::FullScreen),
                guidance: false,
                ..Scene::default()
            },
            Scene {
                telltales: Telltales::default(),
                feed: Some(ClusterDisplayMode::Window),
                guidance: false,
                ..Scene::default()
            },
            Scene {
                telltales: Telltales::default(),
                feed: None,
                guidance: true,
                ..Scene::default()
            },
            Scene {
                telltales: Telltales::default(),
                feed: None,
                guidance: false,
                personal: [PersonalWidget::DrivingAids, PersonalWidget::EngineTemp],
            },
            Scene {
                telltales: Telltales::default(),
                feed: Some(ClusterDisplayMode::Window),
                guidance: false,
                personal: [PersonalWidget::TripComputer, PersonalWidget::Navigation],
            },
        ] {
            for view in ClusterView::ALL {
                let steady = steady_cluster(view, scene, t);
                let has = |paint: Paint| steady.iter().any(|op| op.paint == paint);
                assert_eq!(has(Paint::Fuel), view.shows_full_gauges(), "{view:?}");
                assert_eq!(
                    has(Paint::Group(SPEED_SCALE_MARKS)),
                    view.shows_full_gauges(),
                    "{view:?}"
                );
                assert_eq!(
                    has(Paint::Readings(ReadingGroup::Scale)),
                    view.shows_full_gauges(),
                    "{view:?}"
                );
                assert_eq!(has(LEFT_BASE), view.shows_full_gauges(), "{view:?}");
                assert_eq!(has(Paint::Layer("left-tiles")), view.shows_full_gauges(), "{view:?}");
                assert_eq!(has(Paint::Layer("pane-divider")), view.shows_full_gauges(), "{view:?}");
                assert_eq!(has(Paint::Layer("dark-left")), !view.shows_full_gauges(), "{view:?}");
                assert_eq!(
                    has(Paint::Layer("minimal-halo")),
                    !view.shows_full_gauges(),
                    "{view:?}"
                );
                assert_eq!(
                    has(Paint::Layer("dark-texture")),
                    !view.shows_full_gauges(),
                    "{view:?}"
                );
                assert_eq!(has(Paint::Anzeigen), view == ClusterView::Anzeigen, "{view:?}");
                for origin in [
                    RevealOrigin::Asleep,
                    RevealOrigin::STEADY_PRE_START,
                    RevealOrigin::PreStart { splash_ms: 0.0 },
                    RevealOrigin::PreStart { splash_ms: 3200.0 },
                    RevealOrigin::PreStart { splash_ms: 3500.0 },
                    RevealOrigin::PreStart { splash_ms: 3650.0 },
                ] {
                    let expected_start = match origin {
                        RevealOrigin::Asleep => steady_asleep(),
                        RevealOrigin::PreStart { splash_ms } => {
                            pre_start_splash_frame(splash_ms, scene.telltales.brake, t)
                        }
                    };
                    assert_eq!(
                        reveal_frame(origin, 0.0, view, scene, t),
                        expected_start,
                        "reveal start mismatch for {view:?} ({origin:?}, {scene:?})"
                    );
                    assert_eq!(
                        reveal_frame(origin, reveal_ms, view, scene, t),
                        steady,
                        "reveal endpoint mismatch for {view:?} ({origin:?}, {scene:?})"
                    );
                }
                for from in ClusterView::ALL {
                    if from != view {
                        assert_eq!(
                            view_change_frame(from, view, 0.0, scene, t),
                            steady_cluster(from, scene, t),
                            "view_change start mismatch {from:?} -> {view:?} ({scene:?})"
                        );
                        assert_eq!(
                            view_change_frame(from, view, change_ms, scene, t),
                            steady,
                            "view_change endpoint mismatch {from:?} -> {view:?} ({scene:?})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn telltales_follow_live_state_across_views_reveal_and_keep_unmodelled_layers_off() {
        let t = timing();
        let unmodelled =
            ["cl-dipped-beam", "cl-cruise", "cl-seatbelt", "cl-seating", "cl-passenger"];
        let active = Telltales { brake: true, blind_spot: true, door_open: true };
        let scene = Scene { telltales: active, ..Scene::default() };

        for view in ClusterView::ALL {
            let ops = steady_cluster(view, scene, t);
            for (layer, _) in active.entries() {
                assert!(
                    ops.iter().any(|op| op.paint == Paint::Layer(layer) && op.opacity == 1.0),
                    "expected {layer} in {view:?}"
                );
            }
            for layer in unmodelled {
                assert!(
                    !ops.iter().any(|op| op.paint == Paint::Layer(layer)),
                    "unmodelled {layer} must stay off in {view:?}"
                );
            }
        }

        // Clearing each flag individually removes only its layer.
        for (telltales, expected) in [
            (Telltales { brake: true, ..Telltales::default() }, vec!["cl-brake"]),
            (Telltales { blind_spot: true, ..Telltales::default() }, vec!["cl-proximity"]),
            (Telltales { door_open: true, ..Telltales::default() }, vec!["cl-doors"]),
            (Telltales::default(), vec![]),
        ] {
            let ops =
                steady_cluster(ClusterView::Navigation, Scene { telltales, ..Scene::default() }, t);
            let emitted: Vec<&str> = Telltales::default()
                .entries()
                .into_iter()
                .map(|(layer, _)| layer)
                .filter(|&layer| ops.iter().any(|op| op.paint == Paint::Layer(layer)))
                .collect();
            assert_eq!(emitted, expected, "{telltales:?}");
        }

        // During ignition reveal: bottom-strip lamps crossfade with pre-parking-brake over
        // 720..1000 ms while Paint::SpeedLimit fades in with the left canvas over 1630..1870 ms.
        let mid_strip =
            reveal_frame(RevealOrigin::STEADY_PRE_START, 860.0, ClusterView::Navigation, scene, t);
        let opacity_of =
            |ops: &[Op], paint: Paint| ops.iter().find(|op| op.paint == paint).map(|op| op.opacity);
        let pre_brake = opacity_of(&mid_strip, Paint::Layer("pre-parking-brake")).unwrap();
        let cl_brake = opacity_of(&mid_strip, Paint::Layer("cl-brake")).unwrap();
        assert!((pre_brake + cl_brake - 1.0).abs() < 1e-4, "{pre_brake} + {cl_brake}");
        assert!(
            opacity_of(&mid_strip, Paint::Layer("cl-proximity"))
                .is_some_and(|a| a > 0.0 && a < 1.0)
        );
        assert!(
            opacity_of(&mid_strip, Paint::Layer("cl-doors")).is_some_and(|a| a > 0.0 && a < 1.0)
        );
        assert_eq!(opacity_of(&mid_strip, Paint::SpeedLimit), None);

        let mid_left =
            reveal_frame(RevealOrigin::STEADY_PRE_START, 1750.0, ClusterView::Navigation, scene, t);
        assert_eq!(opacity_of(&mid_left, Paint::Layer("cl-brake")), Some(1.0));
        assert!(opacity_of(&mid_left, Paint::SpeedLimit).is_some_and(|a| a > 0.0 && a < 1.0));
    }

    #[test]
    fn minimal_view_crossfades_full_gauges_and_keeps_minimal_layout_during_theme_wipe() {
        let t = timing();
        let scene = Scene {
            telltales: Telltales { brake: true, ..Telltales::default() },
            feed: Some(ClusterDisplayMode::FullScreen),
            guidance: false,
            ..Scene::default()
        };

        // Mid-transition Navigation -> Minimal: full gauges fade out together over dark-left.
        let mid_to_min =
            view_change_frame(ClusterView::Navigation, ClusterView::Minimal, 310.0, scene, t);
        let fuel_out = mid_to_min.iter().find(|op| op.paint == Paint::Fuel).unwrap();
        let left_out = mid_to_min.iter().find(|op| op.paint == LEFT_BASE).unwrap();
        let tiles_out =
            mid_to_min.iter().find(|op| op.paint == Paint::Layer("left-tiles")).unwrap();
        let div_out =
            mid_to_min.iter().find(|op| op.paint == Paint::Layer("pane-divider")).unwrap();
        let halo_in =
            mid_to_min.iter().find(|op| op.paint == Paint::Layer("minimal-halo")).unwrap();
        let grad_out =
            mid_to_min.iter().find(|op| op.paint == Paint::Group(SPEED_SCALE_MARKS)).unwrap();
        let scale_out =
            mid_to_min.iter().find(|op| op.paint == Paint::Readings(ReadingGroup::Scale)).unwrap();
        assert!(fuel_out.opacity > 0.0 && fuel_out.opacity < 1.0);
        assert_eq!(fuel_out.opacity, left_out.opacity);
        assert_eq!(fuel_out.opacity, tiles_out.opacity);
        assert_eq!(fuel_out.opacity, div_out.opacity);
        assert!((halo_in.opacity - (1.0 - fuel_out.opacity)).abs() < 1e-6);
        assert_eq!(fuel_out.opacity, grad_out.opacity);
        assert_eq!(fuel_out.opacity, scale_out.opacity);
        assert!(mid_to_min.iter().any(|op| op.paint == Paint::Layer("dark-left")));

        // Mid-transition Minimal -> Navigation: full gauges fade in over dark-left.
        let mid_to_nav =
            view_change_frame(ClusterView::Minimal, ClusterView::Navigation, 715.0, scene, t);
        let fuel_in = mid_to_nav.iter().find(|op| op.paint == Paint::Fuel).unwrap();
        assert!(fuel_in.opacity > 0.0 && fuel_in.opacity < 1.0);
        assert!(mid_to_nav.iter().any(|op| op.paint == Paint::Layer("dark-left")));
        assert!(mid_to_nav.iter().any(|op| op.paint == Paint::Layer("minimal-halo")));
        assert!(mid_to_nav.iter().any(|op| op.paint == Paint::Layer("pane-divider")));

        // Theme wipe in Minimal never flashes speed tape, fuel gauge, divider, or left-tiles.
        let wipe = theme_change_frame(ClusterView::Minimal, 400.0, scene, t);
        assert!(!wipe.iter().any(|op| op.paint == Paint::Fuel));
        assert!(!wipe.iter().any(|op| op.paint == Paint::Group(SPEED_SCALE_MARKS)));
        assert!(!wipe.iter().any(|op| op.paint == LEFT_BASE));
        assert!(!wipe.iter().any(|op| op.paint == Paint::Layer("left-tiles")));
        assert!(!wipe.iter().any(|op| op.paint == Paint::Layer("pane-divider")));
        assert!(wipe.iter().any(|op| op.paint == Paint::Layer("dark-left")));
        assert!(wipe.iter().any(|op| op.paint == Paint::Layer("minimal-halo")));
        assert!(wipe.iter().any(|op| op.paint == Paint::Layer("dark-texture")));
    }

    #[test]
    fn fuel_ignition_reveal_fades_over_1270_to_1410_with_scissor_sweep() {
        let t = timing();
        let scene = Scene::default();
        let fuel_op = |ms: f32| {
            reveal_frame(RevealOrigin::STEADY_PRE_START, ms, ClusterView::Navigation, scene, t)
                .into_iter()
                .find(|op| op.paint == Paint::Fuel)
        };
        assert!(fuel_op(1270.0).is_none());
        let early = fuel_op(1340.0).expect("fuel must be fading in at 1340 ms");
        assert!((early.opacity - 0.5).abs() < 1e-4);
        assert_eq!(early.clip, Some(Rect::from_min_size(pos2(1650.0, 612.0), vec2(55.0, 50.0))));

        let mid = fuel_op(1475.0).expect("fuel must be opaque and wiping at 1475 ms");
        assert_eq!(mid.opacity, 1.0);
        let mid_clip = mid.clip.expect("fuel scissor active at 1475 ms");
        assert!((mid_clip.width() - (55.0 + 140.0)).abs() < 1e-3);

        let open = fuel_op(1600.0).expect("fuel must be open at 1600 ms");
        assert_eq!(open.opacity, 1.0);
        assert_eq!(open.clip, None);
    }

    #[test]
    fn pre_start_splash_holds_logo_wipes_header_and_lands_on_steady_pre_start() {
        let t = timing();
        let splash_ms = duration_ms(PRE_START_SPLASH_SCHEDULE.duration);
        for handbrake in [false, true] {
            let start = pre_start_splash_frame(0.0, handbrake, t);
            assert!(start.iter().any(|op| op.paint == Paint::CitroenLogo && op.opacity == 1.0));
            assert!(!start.iter().any(|op| op.paint == Paint::Layer("pre-message")));
            assert_eq!(
                start.iter().any(|op| op.paint == Paint::Layer("pre-parking-brake")),
                handbrake
            );
            // Mid-hold stays identical to t = 0.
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
            assert!(!prompt_in.iter().any(|op| op.paint == Paint::CitroenLogo));
            let msg_in =
                prompt_in.iter().find(|op| op.paint == Paint::Layer("pre-message")).unwrap();
            assert!(msg_in.opacity > 0.0 && msg_in.opacity < 1.0);

            // Mid-wipe (3650 ms): multi-shade non-overlapping header mosaic bricks and full-width
            // bright underline sweep across the top bar while the pre-start prompt is already full
            // brightness.
            let mid = pre_start_splash_frame(3650.0, handbrake, t);
            assert!(!mid.iter().any(|op| op.paint == Paint::CitroenLogo));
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
            // Mosaic bricks in the strip above the underline must not overlap horizontally.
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
            // and all temporary header mosaic bricks/underline glow have cleared, so switching to
            // full `pre-background` at 4200 ms never snaps an unfinished column or brick.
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

            // At 4200 ms: exact match with steady_pre_start.
            assert_eq!(
                pre_start_splash_frame(splash_ms, handbrake, t),
                steady_pre_start(handbrake)
            );
        }
    }

    #[test]
    fn self_test_schedule_covers_every_ramp_and_clears_by_7200_ms() {
        assert_eq!(SELF_TEST_SCHEDULE.duration, std::time::Duration::from_millis(7200));
        // Verify SELF_TEST_SCHEDULE.active covers every ramp declared in SELF_TEST_SLOTS.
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
            self_test_pass(ms, &mut ops);
            ops.into_iter().map(|op| op.paint).collect()
        };
        assert_eq!(
            paints_at(0.0),
            [
                Paint::Group(TELL_TALES_GROUP),
                Paint::Recipe(MotionRecipe::SelfTest),
                Paint::Layer("coolant"),
            ]
        );
        assert_eq!(
            paints_at(2000.0),
            [
                Paint::Group(TELL_TALES_GROUP),
                Paint::Recipe(MotionRecipe::SelfTest),
                Paint::Layer("coolant"),
                Paint::Recipe(MotionRecipe::Service),
            ]
        );
        assert_eq!(
            paints_at(4000.0),
            [Paint::Layer("coolant"), Paint::Recipe(MotionRecipe::Service)]
        );
        assert_eq!(paints_at(6000.0), [Paint::Recipe(MotionRecipe::Service)]);
        assert!(paints_at(duration_ms(SELF_TEST_SCHEDULE.duration)).is_empty());
    }

    #[test]
    fn navigation_waiting_uses_sparse_backdrop_and_notice_without_split_road() {
        let t = timing();
        let waiting = steady_cluster(ClusterView::Navigation, Scene::default(), t);
        assert!(waiting.contains(&Op::clipped(Paint::Group(&PERSONAL_BACKGROUND), 1.0, t.pane)));
        assert!(waiting.contains(&Op::clipped(Paint::NavigationWaiting, 1.0, t.pane)));
        assert!(!waiting.iter().any(|op| match op.paint {
            Paint::Layer(id) => matches!(id, "split-road" | "split-texture"),
            Paint::Group(ids) => ids.contains(&"split-road") || ids.contains(&"split-texture"),
            _ => false,
        }));

        // During ignition reveal, the sparse backdrop fades in ahead of the waiting notice.
        let mid_reveal = reveal_frame(
            RevealOrigin::STEADY_PRE_START,
            1550.0,
            ClusterView::Navigation,
            Scene::default(),
            t,
        );
        let bg = mid_reveal
            .iter()
            .find(|op| op.paint == Paint::Group(&PERSONAL_BACKGROUND))
            .expect("sparse backdrop must fade in during reveal");
        let notice = mid_reveal
            .iter()
            .find(|op| op.paint == Paint::NavigationWaiting)
            .expect("waiting notice must fade in during reveal");
        assert_eq!(bg.clip, Some(t.pane));
        assert_eq!(notice.clip, Some(t.pane));
        assert!(bg.opacity > notice.opacity && notice.opacity > 0.0 && bg.opacity < 1.0);

        // Live LVDS2 feed or active CAN guidance replaces the waiting backdrop and notice.
        for active in [
            Scene { feed: Some(ClusterDisplayMode::FullScreen), ..Scene::default() },
            Scene { guidance: true, ..Scene::default() },
        ] {
            let ops = steady_cluster(ClusterView::Navigation, active, t);
            assert!(!ops.iter().any(|op| op.paint == Paint::NavigationWaiting));
            assert!(!ops.iter().any(|op| op.paint == Paint::Group(&PERSONAL_BACKGROUND)));
        }
    }

    #[test]
    fn fahrhilfen_uses_one_sprite_in_steady_and_crossfade_and_splits_only_during_reveal() {
        let t = timing();
        let combined =
            Paint::LayeredRecipe { backdrop: "assist-texture", recipe: MotionRecipe::Assist };

        let steady = steady_cluster(ClusterView::Fahrhilfen, Scene::default(), t);
        assert!(steady.contains(&Op::clipped(combined, 1.0, t.pane)));
        assert!(!steady.iter().any(|op| op.paint == Paint::Layer("assist-texture")));
        assert!(!steady.iter().any(|op| op.paint == Paint::Recipe(MotionRecipe::Assist)));

        // Mid-crossfade during a MODE change keeps texture + road in one sprite (no bleed-through).
        let mid_change = view_change_frame(
            ClusterView::Navigation,
            ClusterView::Fahrhilfen,
            715.0,
            Scene::default(),
            t,
        );
        let cross = mid_change
            .iter()
            .find(|op| op.paint == combined)
            .expect("Fahrhilfen crossfade must emit one combined sprite");
        assert!(cross.opacity > 0.0 && cross.opacity < 1.0);
        assert!(!mid_change.iter().any(|op| op.paint == Paint::Layer("assist-texture")));
        assert!(!mid_change.iter().any(|op| op.paint == Paint::Recipe(MotionRecipe::Assist)));

        // Mid-reveal separates texture and road alphas until both reach 1.0.
        let mid_reveal = reveal_frame(
            RevealOrigin::STEADY_PRE_START,
            1550.0,
            ClusterView::Fahrhilfen,
            Scene::default(),
            t,
        );
        let tex = mid_reveal
            .iter()
            .find(|op| op.paint == Paint::Layer("assist-texture"))
            .expect("assist-texture fades separately during reveal");
        let road = mid_reveal
            .iter()
            .find(|op| op.paint == Paint::Recipe(MotionRecipe::Assist))
            .expect("Assist recipe fades separately during reveal");
        assert!(tex.opacity > road.opacity && road.opacity > 0.0 && tex.opacity < 1.0);
        assert!(!mid_reveal.iter().any(|op| op.paint == combined));
    }
}
