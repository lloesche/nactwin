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
use super::startup;
use super::timing::{
    BrickColor, DRAWER_ROWS, LEFT_SWEEP_COLS, MOSAIC_COLS, Timing, VIEW_COUNT, smooth,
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

/// Adaptive Cruise Control target following distance cycled by `WheelButton::DriverAssist`
/// (`Normal -> Near -> Far -> Normal`, matching the filmed car).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AccDistance {
    Near = 0,
    #[default]
    Normal = 1,
    Far = 2,
}

impl AccDistance {
    /// Cycles `Normal -> Near -> Far -> Normal` on each press of the steering-wheel ACC button.
    pub const fn next(self) -> Self {
        match self {
            Self::Normal => Self::Near,
            Self::Near => Self::Far,
            Self::Far => Self::Normal,
        }
    }

    /// Index into `Labels::distance` (`["Near", "Normal", "Far"]`).
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Original German cluster label (`Nah`, `Normal`, `Weit`).
    pub const fn german_label(self) -> &'static str {
        match self {
            Self::Near => "Nah",
            Self::Normal => "Normal",
            Self::Far => "Weit",
        }
    }

    /// Whether distance band `1..=3` (`1` = farthest/top, `3` = closest/bottom) is active.
    pub const fn band_active(self, band: u8) -> bool {
        match self {
            Self::Near => band >= 3,
            Self::Normal => band >= 2,
            Self::Far => band >= 1,
        }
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
    /// ACC following-distance artwork (`AssistAcc` or `SplitAcc`) with dynamic active bands,
    /// perspective-shifted wedges, and localized distance label (reads `UpperContext.acc_distance`).
    AccOverlay { backdrop: Option<&'static str>, recipe: MotionRecipe },
    /// Solid brick rectangle in one of the 8 shades (`brick-0..7`), pixel-snapped at draw time
    /// and overlaid with `cell`'s 45° diagonal hatch.
    Brick { color: BrickColor, rect: Rect, cell: HatchCell },
    /// Theme-derived mosaic brick or underline highlight for the pre-start header wipe,
    /// pixel-snapped at draw time.
    HeaderBrick { shade: HeaderBrickShade, rect: Rect },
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
    /// Cruise-control / speed-limiter indicator in the fixed-instruments pane, replacing
    /// `cockpit.json`'s static `cl-cruise` with `cluster-regulation.json` when selected.
    Regulation,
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
    pub const STEADY_PRE_START: Self =
        Self::PreStart { splash_ms: startup::PRE_START_SPLASH_MS as f32 };
}

/// One draw operation in scene coordinates (`2688 × 1512`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Op {
    pub paint: Paint,
    pub opacity: f32,
    pub clip: Option<Rect>,
}

impl Op {
    pub(super) fn layer(id: &'static str) -> Self {
        Self::faded(Paint::Layer(id), 1.0)
    }

    pub(super) fn faded(paint: Paint, opacity: f32) -> Self {
        Self { paint, opacity, clip: None }
    }

    pub(super) fn clipped(paint: Paint, opacity: f32, clip: Rect) -> Self {
        Self { paint, opacity, clip: Some(clip) }
    }
}

/// Live vehicle-state flags driving the cluster's modelled bottom-strip telltale layers.
///
/// Unmodelled `cockpit.json` indicator layers intentionally stay off (and `cl-cruise` is replaced
/// in place by `Paint::Regulation` using `cluster-regulation.json`):
/// - `cl-dipped-beam`: `NIGHT` (`0x036`) is fixed to `0`; headlamp state is not modelled.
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

/// Modelled bottom-strip telltale artwork layer IDs (shared with [`super::startup`] suppression).
pub(super) const TELLTALE_PROXIMITY: &str = "cl-proximity";
pub(super) const TELLTALE_DOORS: &str = "cl-doors";
pub(super) const TELLTALE_BRAKE: &str = "cl-brake";

impl Telltales {
    const COUNT: usize = 3;

    /// Modelled bottom-strip telltale layers in `cockpit.json` `drawOrder`, paired with their
    /// live activation flags (visible across all lit views including `Minimal` and `Dark`
    /// blackout, sharing `cl-status-strip`'s `720..1000 ms` reveal window).
    pub(super) const fn entries(self) -> [(&'static str, bool); Self::COUNT] {
        [
            (TELLTALE_PROXIMITY, self.blind_spot),
            (TELLTALE_DOORS, self.door_open),
            (TELLTALE_BRAKE, self.brake),
        ]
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
    /// Temporary ACC following-distance callout is active on the cluster.
    pub acc_callout: bool,
}

impl Default for Scene {
    fn default() -> Self {
        Self {
            telltales: Telltales::default(),
            feed: None,
            guidance: false,
            personal: PersonalConfig::DEFAULT_SLOTS,
            acc_callout: false,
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
pub(super) enum Fade {
    In(f32, f32),
    Out(f32, f32),
}

impl Fade {
    pub(super) fn eval(self, t: f32) -> f32 {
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
/// Speed-tape graduation ticks and fixed red pointer drawn behind the three scale numerals.
pub(in crate::dashboard) const SPEED_SCALE_MARKS: &[&str] = &["speed-ticks", "speed-pointer"];
const STATIC_BACKDROPS: [&str; 9] = [
    "lvds-navigation",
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
/// telltales, trip/odometer, up to four left-canvas layers during crossfade, regulation, speed
/// limit, `pane-night`, `pane-divider`, foreground.
const BASE_CLUSTER_OPS: usize =
    CLUSTER_CHROME.len() + CLUSTER_FOREGROUND.len() + Telltales::COUNT + 9;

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
    STATIC_BACKDROPS
        .into_iter()
        .chain([SELECTION_LAYER, "personal-divider", "cl-speed-limit"])
        .chain(ITEM_LAYERS)
        .chain(PERSONAL_BACKGROUND)
        .chain(slots)
        .chain(telltales)
        .chain(startup::required_layers())
}

/// Display list for the asleep upper panel (`UpperDisplay::Dark`): only the black map slot.
pub fn steady_asleep() -> Vec<Op> {
    vec![Op::layer("lvds-navigation")]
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
    cluster_frame(8, ClusterView::Personal.full_gauge_alpha(), to.telltales, |ops| {
        personal::dissolve(from, to, progress, timing.pane, ops);
        if to.acc_callout && !to.personal.contains(&PersonalWidget::DrivingAids) {
            push_split_acc_callout(1.0, 1.0, personal::slot_rects(timing.pane)[1], ops);
        }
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
    ops.push(Op::faded(Paint::Regulation, 1.0));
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
/// Matches [`startup::steady_pre_start`] / [`startup::pre_start_splash_frame`] / [`steady_asleep`]
/// at `t_ms = 0.0` and [`steady_cluster`] at `t_ms = 2050.0`.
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
            startup::push_reveal_pre_start(
                splash_ms,
                t_ms,
                scene.telltales.brake,
                timing,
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
    push_faded(&mut ops, Paint::Regulation, left_alpha);
    push_faded(&mut ops, Paint::SpeedLimit, left_alpha);
    push_faded(&mut ops, Paint::Layer("pane-night"), Fade::In(1290.0, 1570.0).eval(t_ms));
    push_reveal_view_content(view, scene, t_ms, timing.pane, &mut ops);
    push_faded(&mut ops, Paint::Layer("pane-divider"), full_alpha * left_alpha);

    for slot in CLUSTER_FOREGROUND {
        push_faded(&mut ops, slot.paint, slot.alpha(full_alpha) * slot.reveal.eval(t_ms));
    }
    ops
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

/// Elapsed ignition-reveal time (ms) by which all four covering cluster regions (`cl-header-art`,
/// `cl-status-strip`, `cl-fixed-instruments`/`dark-left`, and `pane-night`) reach full opacity,
/// occluding both the outgoing pre-start backdrop and the body sweep bricks beneath them.
pub(super) const REVEAL_OCCLUDED_MS: f32 = 1870.0;

/// Appends the 10×10 ignition brick sweep across the whole cluster body (`timing.body`).
///
/// Skipped once `t_ms >= REVEAL_OCCLUDED_MS` because `cl-fixed-instruments`/`dark-left` and
/// `pane-night` above it are both 100 % opaque by that time.
pub fn sweep_pass(t_ms: f32, timing: &Timing, out: &mut Vec<Op>) {
    if t_ms >= REVEAL_OCCLUDED_MS {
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

pub(super) fn push_faded(ops: &mut Vec<Op>, paint: Paint, opacity: f32) {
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
    let split_callout = scene.acc_callout
        && match view {
            ClusterView::Fahrhilfen => false,
            ClusterView::Personal => !scene.personal.contains(&PersonalWidget::DrivingAids),
            ClusterView::Navigation | ClusterView::Anzeigen | ClusterView::Minimal => true,
        };
    let [left_slot, right_slot] = personal::slot_rects(pane);
    let nav_clip = if split_callout { left_slot } else { pane };
    match view {
        ClusterView::Anzeigen => push_clipped(ops, Paint::Anzeigen, tex_alpha, pane),
        ClusterView::Personal => personal::push_content(scene, tex_alpha, road_alpha, pane, ops),
        ClusterView::Navigation if scene.feed == Some(ClusterDisplayMode::FullScreen) => {
            push_clipped(ops, Paint::Feed { rect: pane }, road_alpha, nav_clip);
        }
        ClusterView::Navigation if scene.guidance => {
            push_clipped(ops, Paint::Guidance { rect: pane }, road_alpha, nav_clip);
        }
        ClusterView::Navigation => {
            push_clipped(ops, Paint::Group(&PERSONAL_BACKGROUND), tex_alpha, nav_clip);
            push_clipped(ops, Paint::NavigationWaiting, road_alpha, nav_clip);
        }
        ClusterView::Fahrhilfen if scene.acc_callout && tex_alpha == road_alpha => {
            push_clipped(
                ops,
                Paint::AccOverlay {
                    backdrop: Some("assist-texture"),
                    recipe: MotionRecipe::AssistAcc,
                },
                tex_alpha,
                pane,
            );
        }
        ClusterView::Fahrhilfen if scene.acc_callout => {
            push_clipped(ops, Paint::Layer("assist-texture"), tex_alpha, pane);
            push_clipped(
                ops,
                Paint::AccOverlay { backdrop: None, recipe: MotionRecipe::AssistAcc },
                road_alpha,
                pane,
            );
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
    if split_callout {
        push_split_acc_callout(tex_alpha, road_alpha, right_slot, ops);
    }
}

fn push_split_acc_callout(tex_alpha: f32, road_alpha: f32, right_slot: Rect, ops: &mut Vec<Op>) {
    push_clipped(ops, Paint::Layer("pane-night"), tex_alpha, right_slot);
    push_clipped(
        ops,
        Paint::AccOverlay { backdrop: None, recipe: MotionRecipe::SplitAcc },
        road_alpha,
        right_slot,
    );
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
    fn every_animation_endpoint_equals_its_steady_display_list() {
        let t = timing();
        let reveal_ms = duration_ms(REVEAL_DURATION);
        let change_ms = duration_ms(CHANGE_DURATION);
        let all_telltales = Telltales { brake: true, blind_spot: true, door_open: true };
        for scene in [
            Scene { telltales: all_telltales, ..Scene::default() },
            Scene {
                telltales: Telltales { brake: true, ..Telltales::default() },
                ..Scene::default()
            },
            Scene { feed: Some(ClusterDisplayMode::FullScreen), ..Scene::default() },
            Scene { feed: Some(ClusterDisplayMode::Window), ..Scene::default() },
            Scene { guidance: true, ..Scene::default() },
            Scene {
                personal: [PersonalWidget::DrivingAids, PersonalWidget::EngineTemp],
                ..Scene::default()
            },
            Scene {
                feed: Some(ClusterDisplayMode::Window),
                personal: [PersonalWidget::TripComputer, PersonalWidget::Navigation],
                ..Scene::default()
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
                            startup::pre_start_splash_frame(splash_ms, scene.telltales.brake, t)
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
