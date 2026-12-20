//! Pure upper-panel frame composer: turns a cluster display state and elapsed animation times
//! into one ordered display list (`Vec<Op>`) in 2688 × 1512 scene coordinates.
//!
//! Every upper-panel state — asleep, pre-start, steady cluster in any MODE view, dark blackout
//! endpoint, MODE drawer, highlight glide/wrap, 6×10 mosaic view change, and ignition reveal —
//! emits ops through the same display-list primitives so the draw path carries zero per-animation
//! flags. Every animation start and end point emits the exact same display list as its steady
//! state.

use eframe::egui::{Rect, Vec2, pos2, vec2};

use super::timing::{
    BrickColor, DRAWER_ROWS, LEFT_SWEEP_COLS, MOSAIC_COLS, Timing, VIEW_COUNT, smooth,
};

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
    /// Circular road speed-limit sign in the fixed-instruments pane.
    SpeedLimit,
}

/// What one display-list operation paints.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Paint {
    /// One stationary artwork layer as a cached sprite (cluster layers omit font-replaced paths).
    Layer(&'static str),
    /// One artwork layer shifted by `offset` in scene units (used by the MODE selection bar).
    TranslatedLayer { id: &'static str, offset: Vec2 },
    /// Multiple artwork layers composited into one cached sprite before applying opacity.
    Group(&'static [&'static str]),
    /// Solid brick rectangle in one of the 8 shades (`brick-0..7`), pixel-snapped at draw time.
    Brick { color: BrickColor, rect: Rect },
    /// Live LVDS2 navigation video texture in the right pane.
    Feed,
    /// CAN turn-by-turn guidance overlay in the right pane (when no live LVDS2 feed is present).
    Guidance,
    /// Live lettering and icons for one cluster reading group.
    Readings(ReadingGroup),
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

    fn clipped(paint: Paint, opacity: f32, clip: Rect) -> Self {
        Self { paint, opacity, clip: Some(clip) }
    }
}

/// Plain external facts the upper-panel composer needs for one frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Scene {
    /// Parking brake engaged (shows `pre-parking-brake` on pre-start).
    pub handbrake: bool,
    /// Live LVDS2 video texture is available for the right pane.
    pub feed: bool,
    /// CAN turn-by-turn guidance has active content to show when no LVDS2 feed is present.
    pub guidance: bool,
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

/// Resolved content of the right configurable pane for one `(ClusterView, Scene)` pair.
#[derive(Clone, Copy)]
enum ViewContent {
    Feed,
    Guidance,
    /// Single artwork layer clipped to the right pane (e.g. `Minimal`'s dark mosaic wallpaper).
    Layer(&'static str),
    /// Two-layer backdrop `[texture, road]`, composited as one sprite when fully opaque or
    /// crossfading as a view.
    Backdrop(&'static [&'static str; 2]),
}

fn view_content(view: ClusterView, scene: Scene) -> Option<ViewContent> {
    match view {
        ClusterView::Navigation if scene.feed => Some(ViewContent::Feed),
        ClusterView::Navigation if scene.guidance => Some(ViewContent::Guidance),
        ClusterView::Navigation => Some(ViewContent::Backdrop(SPLIT_GROUP)),
        ClusterView::Fahrhilfen => Some(ViewContent::Backdrop(ASSIST_GROUP)),
        ClusterView::Minimal => Some(ViewContent::Layer("dark-texture")),
        ClusterView::Anzeigen | ClusterView::Personal => None,
    }
}

/// Visibility scope of a cluster slot across full views vs. [`ClusterView::Minimal`].
#[derive(Clone, Copy)]
enum GaugeScope {
    /// Shown in every lit cluster view, including `Minimal` and Dark blackout.
    Always,
    /// Shown only in full-gauge views (hidden in `Minimal` and Dark blackout).
    FullGauges,
}

impl GaugeScope {
    fn alpha(self, full_alpha: f32) -> f32 {
        match self {
            GaugeScope::Always => 1.0,
            GaugeScope::FullGauges => full_alpha,
        }
    }

    fn is_shown(self, full_gauges: bool) -> bool {
        match self {
            GaugeScope::Always => true,
            GaugeScope::FullGauges => full_gauges,
        }
    }
}

/// One cluster chrome or foreground slot with its visibility scope and ignition reveal window.
#[derive(Clone, Copy)]
struct ClusterSlot {
    paint: Paint,
    scope: GaugeScope,
    reveal: Fade,
}

impl ClusterSlot {
    const fn always(paint: Paint, reveal: Fade) -> Self {
        Self { paint, scope: GaugeScope::Always, reveal }
    }

    const fn full_gauges(paint: Paint, reveal: Fade) -> Self {
        Self { paint, scope: GaugeScope::FullGauges, reveal }
    }
}

const ITEM_LAYERS: [&str; VIEW_COUNT] = ["item-0", "item-1", "item-2", "item-3", "item-4"];
const SPLIT_GROUP: &[&str; 2] = &["split-texture", "split-road"];
const ASSIST_GROUP: &[&str; 2] = &["assist-texture", "assist-road"];
const STATIC_BACKDROPS: [&str; 6] = [
    "lvds-navigation",
    "pre-background",
    "cl-fixed-instruments",
    "dark-left",
    "pane-night",
    "dark-texture",
];
const SELECTION_LAYER: &str = "selection";
/// Pre-start placeholder digit layers replaced by live cluster font readings (`FieldId::Trip` and
/// `FieldId::Odometer`).
const PRE_START_PLACEHOLDERS: [&str; 2] = ["pre-trip", "pre-odometer"];

/// Header and bottom-strip chrome layers with their visibility scopes and ignition reveal windows.
const CLUSTER_CHROME: [ClusterSlot; 7] = [
    ClusterSlot::always(Paint::Layer("cl-header-art"), Fade::In(1450.0, 1800.0)),
    ClusterSlot::always(Paint::Layer("cl-temperature"), Fade::In(1620.0, 1820.0)),
    ClusterSlot::always(Paint::Readings(ReadingGroup::Header), Fade::In(1620.0, 1820.0)),
    ClusterSlot::always(Paint::Layer("cl-status-strip"), Fade::In(720.0, 1000.0)),
    ClusterSlot::always(Paint::Layer("cl-trip"), Fade::In(720.0, 1000.0)),
    ClusterSlot::always(Paint::Layer("cl-odometer"), Fade::In(720.0, 1000.0)),
    ClusterSlot::full_gauges(Paint::Layer("cl-fuel"), Fade::In(1290.0, 1570.0)),
];

/// Left-pane foreground instruments drawn above the body sweep / backgrounds.
const CLUSTER_FOREGROUND: [ClusterSlot; 5] = [
    ClusterSlot::always(Paint::Readings(ReadingGroup::Gear), Fade::In(1400.0, 1580.0)),
    ClusterSlot::full_gauges(Paint::Layer("cl-graduations"), Fade::In(1770.0, 1980.0)),
    ClusterSlot::full_gauges(Paint::Readings(ReadingGroup::Scale), Fade::In(1770.0, 1980.0)),
    ClusterSlot::always(Paint::Layer("cl-speed"), Fade::In(1830.0, 2050.0)),
    ClusterSlot::always(Paint::Readings(ReadingGroup::Speed), Fade::In(1830.0, 2050.0)),
];

/// Pre-start layers (after `pre-background`) in `pre-start.json` `drawOrder` with their ignition
/// fade-out windows. Validated against `Artwork::pre_start` by [`super::check`].
const PRE_START_LAYERS: [(&str, bool, Fade); 7] = [
    ("pre-passenger", false, Fade::Out(1450.0, 1800.0)),
    ("pre-pedals", false, Fade::Out(400.0, 670.0)),
    ("pre-message", false, Fade::Out(530.0, 800.0)),
    ("pre-start-badge", false, Fade::Out(400.0, 670.0)),
    ("pre-parking-brake", true, Fade::Out(720.0, 1000.0)),
    ("pre-trip-unit", false, Fade::Out(720.0, 1000.0)),
    ("pre-odometer-unit", false, Fade::Out(720.0, 1000.0)),
];

/// Every artwork layer ID that the upper-panel composer can emit, checked by [`super::check`].
pub fn required_layers() -> impl Iterator<Item = &'static str> {
    let slots =
        CLUSTER_CHROME.iter().chain(&CLUSTER_FOREGROUND).filter_map(|slot| match slot.paint {
            Paint::Layer(id) => Some(id),
            _ => None,
        });
    let pre_start = PRE_START_LAYERS.iter().map(|&(id, _, _)| id);
    STATIC_BACKDROPS
        .into_iter()
        .chain(std::iter::once(SELECTION_LAYER))
        .chain(ITEM_LAYERS)
        .chain(SPLIT_GROUP.iter().copied())
        .chain(ASSIST_GROUP.iter().copied())
        .chain(slots)
        .chain(pre_start)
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
        .chain(PRE_START_LAYERS.iter().map(|&(id, _, _)| id))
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

/// Display list for the steady pre-start prompt (`UpperDisplay::PreStart`).
pub fn steady_pre_start(handbrake: bool) -> Vec<Op> {
    let mut ops = Vec::with_capacity(9);
    ops.push(Op::layer("pre-background"));
    for &(layer, needs_handbrake, _) in &PRE_START_LAYERS {
        if !needs_handbrake || handbrake {
            ops.push(Op::layer(layer));
        }
    }
    ops.push(Op::faded(Paint::Readings(ReadingGroup::TripOdometer), 1.0));
    ops
}

/// Display list for the Dark blackout endpoint (cluster lit, blackout active).
///
/// Shares the exact visual composition of [`ClusterView::Minimal`] (plain dark left backdrop,
/// right-pane dark mosaic wallpaper, no speed-tape graduations or fuel gauge).
pub fn steady_dark(timing: &Timing) -> Vec<Op> {
    steady_cluster(ClusterView::Minimal, Scene::default(), timing)
}

/// Display list for the steady lit cluster in `view` (no reveal or view change in progress).
pub fn steady_cluster(view: ClusterView, scene: Scene, timing: &Timing) -> Vec<Op> {
    let full_alpha = if view.shows_full_gauges() { 1.0 } else { 0.0 };
    cluster_frame(21, full_alpha, |ops| push_view_content(view, scene, 1.0, timing.pane, ops))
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
    cluster_frame(80, full_alpha, |ops| {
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
    let full_alpha = if view.shows_full_gauges() { 1.0 } else { 0.0 };
    cluster_frame(80, full_alpha, |ops| {
        push_view_content(view, scene, 1.0, timing.pane, ops);
        mosaic_pass(t_ms, SweepDirection::Forward, timing, ops);
    })
}

fn cluster_frame(
    capacity: usize,
    full_alpha: f32,
    right_pane: impl FnOnce(&mut Vec<Op>),
) -> Vec<Op> {
    let mut ops = Vec::with_capacity(capacity);
    for slot in CLUSTER_CHROME {
        push_faded(&mut ops, slot.paint, slot.scope.alpha(full_alpha));
    }
    ops.push(Op::faded(Paint::Readings(ReadingGroup::TripOdometer), 1.0));
    // `dark-left` covers the exact bounds of `cl-fixed-instruments` without its checkerboard
    // tiles; omit it once `cl-fixed-instruments` is fully opaque above it.
    if full_alpha < 1.0 {
        ops.push(Op::layer("dark-left"));
    }
    push_faded(&mut ops, Paint::Layer("cl-fixed-instruments"), full_alpha);
    ops.push(Op::faded(Paint::Readings(ReadingGroup::SpeedLimit), 1.0));
    ops.push(Op::layer("pane-night"));
    right_pane(&mut ops);
    for slot in CLUSTER_FOREGROUND {
        push_faded(&mut ops, slot.paint, slot.scope.alpha(full_alpha));
    }
    ops
}

/// Display list for the 2050 ms ignition reveal at elapsed `t_ms`.
///
/// Leaves out the unmodelled startup lamps and matches [`steady_pre_start`] / [`steady_asleep`] at
/// `t_ms = 0.0` and [`steady_cluster`] at `t_ms = 2050.0`.
pub fn reveal_frame(
    from_pre_start: bool,
    t_ms: f32,
    view: ClusterView,
    scene: Scene,
    timing: &Timing,
) -> Vec<Op> {
    let full_gauges = view.shows_full_gauges();
    let mut ops = Vec::with_capacity(120);
    if from_pre_start {
        // All four covering cluster regions (`cl-header-art`, `cl-status-strip`,
        // `cl-fixed-instruments`/`dark-left`, `pane-night`) are opaque by 1870 ms, so drop the
        // occluded pre-start backdrop once covered.
        if t_ms < 1870.0 {
            ops.push(Op::layer("pre-background"));
        }
        for &(layer, needs_handbrake, fade) in &PRE_START_LAYERS {
            if !needs_handbrake || scene.handbrake {
                push_faded(&mut ops, Paint::Layer(layer), fade.eval(t_ms));
            }
        }
    } else if t_ms < 1570.0 {
        // Waking from asleep (`UpperDisplay::Dark`): keep the black map slot until `pane-night`
        // reaches full opacity at 1570 ms.
        ops.push(Op::layer("lvds-navigation"));
    }

    for slot in CLUSTER_CHROME {
        if slot.scope.is_shown(full_gauges) {
            push_faded(&mut ops, slot.paint, slot.reveal.eval(t_ms));
        }
    }
    let trip_alpha = if from_pre_start { 1.0 } else { Fade::In(720.0, 1000.0).eval(t_ms) };
    push_faded(&mut ops, Paint::Readings(ReadingGroup::TripOdometer), trip_alpha);

    sweep_pass(t_ms, timing, &mut ops);

    let left_layer = if full_gauges { "cl-fixed-instruments" } else { "dark-left" };
    push_faded(&mut ops, Paint::Layer(left_layer), Fade::In(1630.0, 1870.0).eval(t_ms));
    push_faded(
        &mut ops,
        Paint::Readings(ReadingGroup::SpeedLimit),
        Fade::In(1630.0, 1870.0).eval(t_ms),
    );
    push_faded(&mut ops, Paint::Layer("pane-night"), Fade::In(1290.0, 1570.0).eval(t_ms));
    push_reveal_view_content(view, scene, t_ms, timing.pane, &mut ops);

    for slot in CLUSTER_FOREGROUND {
        if slot.scope.is_shown(full_gauges) {
            push_faded(&mut ops, slot.paint, slot.reveal.eval(t_ms));
        }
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
                Paint::Brick { color: timing.drawer_colors[r][0], rect },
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
                Paint::Brick { color: timing.drawer_colors[r][1], rect },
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
                    Paint::Brick { color: timing.tile_colors[r][c], rect },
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
        let (width, x_base) = if c < LEFT_SWEEP_COLS {
            (left_w, split_x - (LEFT_SWEEP_COLS - c) as f32 * left_w)
        } else {
            (right_w, split_x + (c - LEFT_SWEEP_COLS) as f32 * right_w)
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
                    Paint::Brick { color: timing.tile_colors[r][c % MOSAIC_COLS], rect },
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

fn push_view_content(view: ClusterView, scene: Scene, opacity: f32, pane: Rect, ops: &mut Vec<Op>) {
    if opacity <= 0.0 {
        return;
    }
    let Some(content) = view_content(view, scene) else { return };
    let paint = match content {
        ViewContent::Feed => Paint::Feed,
        ViewContent::Guidance => Paint::Guidance,
        ViewContent::Layer(id) => Paint::Layer(id),
        ViewContent::Backdrop(group) => Paint::Group(group.as_slice()),
    };
    ops.push(Op::clipped(paint, opacity, pane));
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
    if tex_alpha >= 1.0 && road_alpha >= 1.0 {
        push_view_content(view, scene, 1.0, pane, ops);
        return;
    }
    let Some(content) = view_content(view, scene) else { return };
    match content {
        ViewContent::Feed => {
            if road_alpha > 0.0 {
                ops.push(Op::clipped(Paint::Feed, road_alpha, pane));
            }
        }
        ViewContent::Guidance => {
            if road_alpha > 0.0 {
                ops.push(Op::clipped(Paint::Guidance, road_alpha, pane));
            }
        }
        ViewContent::Layer(id) => {
            if tex_alpha > 0.0 {
                ops.push(Op::clipped(Paint::Layer(id), tex_alpha, pane));
            }
        }
        ViewContent::Backdrop(group) => {
            if tex_alpha > 0.0 {
                ops.push(Op::clipped(Paint::Layer(group[0]), tex_alpha, pane));
            }
            if road_alpha > 0.0 {
                ops.push(Op::clipped(Paint::Layer(group[1]), road_alpha, pane));
            }
        }
    }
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
                Paint::Brick { color, rect } => Some((color, rect)),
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
                Paint::Brick { color, rect } => {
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
        let Paint::Brick { color, rect } = tile60.paint else { unreachable!() };
        assert_eq!(color, t.tile_colors[6][0]);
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
        let Paint::Brick { rect, color } = brick.paint else { unreachable!() };
        assert_eq!(color, t.tile_colors[9][0]);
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
        let Paint::Brick { rect: rrect, .. } = right_brick.paint else { unreachable!() };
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
        for scene in [
            Scene { handbrake: true, feed: false, guidance: false },
            Scene { handbrake: false, feed: true, guidance: false },
            Scene { handbrake: false, feed: false, guidance: true },
        ] {
            for view in ClusterView::ALL {
                let steady = steady_cluster(view, scene, t);
                let has = |paint: Paint| steady.iter().any(|op| op.paint == paint);
                assert_eq!(has(Paint::Layer("cl-fuel")), view.shows_full_gauges(), "{view:?}");
                assert_eq!(
                    has(Paint::Layer("cl-graduations")),
                    view.shows_full_gauges(),
                    "{view:?}"
                );
                assert_eq!(
                    has(Paint::Readings(ReadingGroup::Scale)),
                    view.shows_full_gauges(),
                    "{view:?}"
                );
                assert_eq!(
                    has(Paint::Layer("cl-fixed-instruments")),
                    view.shows_full_gauges(),
                    "{view:?}"
                );
                assert_eq!(has(Paint::Layer("dark-left")), !view.shows_full_gauges(), "{view:?}");
                assert_eq!(
                    has(Paint::Layer("dark-texture")),
                    !view.shows_full_gauges(),
                    "{view:?}"
                );
                for from_pre in [false, true] {
                    let expected_start =
                        if from_pre { steady_pre_start(scene.handbrake) } else { steady_asleep() };
                    assert_eq!(
                        reveal_frame(from_pre, 0.0, view, scene, t),
                        expected_start,
                        "reveal start mismatch for {view:?} (from_pre={from_pre}, {scene:?})"
                    );
                    assert_eq!(
                        reveal_frame(from_pre, reveal_ms, view, scene, t),
                        steady,
                        "reveal endpoint mismatch for {view:?} (from_pre={from_pre}, {scene:?})"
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
            assert_eq!(steady_dark(t), steady_cluster(ClusterView::Minimal, scene, t));
        }
    }

    #[test]
    fn minimal_view_crossfades_full_gauges_and_keeps_minimal_layout_during_theme_wipe() {
        let t = timing();
        let scene = Scene { handbrake: true, feed: true, guidance: false };

        // Mid-transition Navigation -> Minimal: full gauges fade out together over dark-left.
        let mid_to_min =
            view_change_frame(ClusterView::Navigation, ClusterView::Minimal, 310.0, scene, t);
        let fuel_out = mid_to_min.iter().find(|op| op.paint == Paint::Layer("cl-fuel")).unwrap();
        let left_out =
            mid_to_min.iter().find(|op| op.paint == Paint::Layer("cl-fixed-instruments")).unwrap();
        let grad_out =
            mid_to_min.iter().find(|op| op.paint == Paint::Layer("cl-graduations")).unwrap();
        let scale_out =
            mid_to_min.iter().find(|op| op.paint == Paint::Readings(ReadingGroup::Scale)).unwrap();
        assert!(fuel_out.opacity > 0.0 && fuel_out.opacity < 1.0);
        assert_eq!(fuel_out.opacity, left_out.opacity);
        assert_eq!(fuel_out.opacity, grad_out.opacity);
        assert_eq!(fuel_out.opacity, scale_out.opacity);
        assert!(mid_to_min.iter().any(|op| op.paint == Paint::Layer("dark-left")));

        // Mid-transition Minimal -> Navigation: full gauges fade in over dark-left.
        let mid_to_nav =
            view_change_frame(ClusterView::Minimal, ClusterView::Navigation, 715.0, scene, t);
        let fuel_in = mid_to_nav.iter().find(|op| op.paint == Paint::Layer("cl-fuel")).unwrap();
        assert!(fuel_in.opacity > 0.0 && fuel_in.opacity < 1.0);
        assert!(mid_to_nav.iter().any(|op| op.paint == Paint::Layer("dark-left")));

        // Theme wipe in Minimal never flashes speed tape, fuel gauge, or cl-fixed-instruments.
        let wipe = theme_change_frame(ClusterView::Minimal, 400.0, scene, t);
        assert!(!wipe.iter().any(|op| op.paint == Paint::Layer("cl-fuel")));
        assert!(!wipe.iter().any(|op| op.paint == Paint::Layer("cl-graduations")));
        assert!(!wipe.iter().any(|op| op.paint == Paint::Layer("cl-fixed-instruments")));
        assert!(wipe.iter().any(|op| op.paint == Paint::Layer("dark-left")));
        assert!(wipe.iter().any(|op| op.paint == Paint::Layer("dark-texture")));
    }
}
