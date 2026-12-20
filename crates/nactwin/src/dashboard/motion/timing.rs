//! Pure timing curves and validated timing tables for the upper cluster's animations.
//!
//! Reads the `timing` object from `assets/cockpit/cluster-motion.json` into fixed-size validated
//! tables: the MODE drawer's per-row stagger tracks and right-brick delays, the highlight glide
//! curve, the 6×10 mosaic view-change colour/delay grids, and the ignition sweep's row wake
//! offsets. Everything here is pure data and pure math (milliseconds in, normalised progress out).

use std::time::{Duration, Instant};

use eframe::egui::{Rect, pos2, vec2};
use serde::Deserialize;

/// Number of horizontal brick rows spanning the cluster body (`10 × 48 = 480`).
pub const DRAWER_ROWS: usize = 10;
/// Number of mosaic columns across the right pane (`6 × 800/6 = 800`).
pub const MOSAIC_COLS: usize = 6;
/// Number of ignition-sweep columns across the left instruments pane.
pub const LEFT_SWEEP_COLS: usize = 4;
/// Number of selectable views in the MODE drawer.
pub const VIEW_COUNT: usize = 5;
/// Number of brick shade entries (`brick-0` through `brick-7`).
pub const BRICK_COLORS: usize = 8;

/// Duration of the 6×10 mosaic view switch.
pub const CHANGE_DURATION: Duration = Duration::from_millis(1050);
/// Duration of the ignition main reveal.
pub const REVEAL_DURATION: Duration = Duration::from_millis(2050);

/// Static description of a finite animation timeline: total duration and optional millisecond
/// windows `[start_ms, end_ms)` during which visual state changes continuously.
///
/// An empty `active` slice marks a continuous animation across `0..duration`
/// ([`Schedule::continuous`]). When `active` is non-empty ([`Schedule::windowed`]), time outside
/// those windows is a static plateau so [`Timeline::next_change`] sleeps directly to the next
/// active edge without burning frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Schedule {
    pub duration: Duration,
    pub active: &'static [(u32, u32)],
}

impl Schedule {
    /// Continuous animation active throughout `0..duration`.
    pub const fn continuous(duration: Duration) -> Self {
        Self { duration, active: &[] }
    }

    /// Piecewise animation active only inside the given `[start_ms, end_ms)` windows.
    pub const fn windowed(duration_ms: u32, active: &'static [(u32, u32)]) -> Self {
        Self { duration: Duration::from_millis(duration_ms as u64), active }
    }
}

/// One running instance of a [`Schedule`] anchored at `started`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeline {
    started: Instant,
    schedule: Schedule,
}

impl Timeline {
    /// Starts a new timeline at `started`.
    pub const fn start(started: Instant, schedule: Schedule) -> Self {
        Self { started, schedule }
    }

    /// Elapsed milliseconds clamped to `[0.0, schedule.duration]`.
    pub fn elapsed_ms(self, now: Instant) -> f32 {
        duration_ms(now.saturating_duration_since(self.started).min(self.schedule.duration))
    }

    /// Returns the exact completion instant once `now` is at or past `started + schedule.duration`.
    pub fn ended_at(self, now: Instant) -> Option<Instant> {
        (now.saturating_duration_since(self.started) >= self.schedule.duration)
            .then_some(self.started + self.schedule.duration)
    }

    /// Delay until the next frame is needed: `Some(Duration::ZERO)` inside an active window,
    /// `Some(remaining)` while resting on a static plateau before the next edge, or `None` once
    /// the timeline has finished.
    pub fn next_change(self, now: Instant) -> Option<Duration> {
        let elapsed = now.saturating_duration_since(self.started);
        if elapsed >= self.schedule.duration {
            return None;
        }
        if self.schedule.active.is_empty() {
            return Some(Duration::ZERO);
        }
        let mut next_edge = self.schedule.duration;
        for &(start_ms, end_ms) in self.schedule.active {
            if start_ms >= end_ms {
                continue;
            }
            let start = Duration::from_millis(u64::from(start_ms));
            let end = Duration::from_millis(u64::from(end_ms));
            if elapsed >= start && elapsed < end {
                return Some(Duration::ZERO);
            }
            if start > elapsed && start < next_edge {
                next_edge = start;
            }
        }
        Some(next_edge - elapsed)
    }
}

/// Duration of one mosaic tile's travel and fade (`S(u, 520, 927)` / `S(u, 425, 927)`).
const MOSAIC_TILE_MS: f32 = 927.0;
/// Duration of one right-side drawer brick's slide (`S(u, d, d + 355)`).
const DRAWER_RIGHT_SLIDE_MS: f32 = 355.0;
/// Last drawer fade-in/out edge in `drawer_pass` (`S(u, 270, 500)`).
const DRAWER_FADE_END_MS: f32 = 500.0;
/// Delay before the incoming wrap selection bar begins its glide (`6−2g(t−66)`).
const WRAP_SECOND_BAR_OFFSET: Duration = Duration::from_millis(66);

/// Converts an exact `Duration` to elapsed milliseconds in `f32` without `as_secs_f32` rounding
/// integer milliseconds below their target (e.g. `770 ms` stays `770.0`).
pub fn duration_ms(d: Duration) -> f32 {
    (d.as_secs_f64() * 1000.0) as f32
}

/// Converts a validated non-negative millisecond value to an exact `Duration`.
fn ms_to_duration(ms: f32) -> Duration {
    Duration::from_nanos((f64::from(ms) * 1_000_000.0).round() as u64)
}

/// Validated index (`0..8`) into `Artwork::brick_colors`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BrickColor(u8);

impl BrickColor {
    /// Index in `0..BRICK_COLORS`, guaranteed in bounds by construction.
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Cubic smoothstep `S(t, a, b) = u²(3 − 2u)` with `u = clamp((t − a) / (b − a), 0, 1)`.
///
/// Returns `0.0` at or before `a`, `1.0` at or after `b`, and stays finite even if `b <= a`.
pub fn smooth(t: f32, a: f32, b: f32) -> f32 {
    if !t.is_finite() || t <= a {
        return 0.0;
    }
    if t >= b || b <= a {
        return 1.0;
    }
    let u = ((t - a) / (b - a)).clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

/// Piecewise-linear progress curve sampled in milliseconds, clamped at both endpoints and
/// normalised to `0.0..=1.0`.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    times: Vec<f32>,
    values: Vec<f32>,
}

impl Track {
    /// Builds a validated track from strictly increasing `times` (ms) and matching `percentages`
    /// (`0.0..=100.0`).
    pub fn from_percentages(times: Vec<f32>, percentages: &[f32]) -> Result<Self, String> {
        if times.len() < 2 {
            return Err("timing track requires at least 2 sample points".to_owned());
        }
        if times.len() != percentages.len() {
            return Err(format!(
                "timing track length mismatch: {} times vs {} values",
                times.len(),
                percentages.len()
            ));
        }
        for (i, &t) in times.iter().enumerate() {
            if !t.is_finite() || t < 0.0 {
                return Err(format!("invalid track timestamp at index {i}: {t}"));
            }
            if i > 0 && t <= times[i - 1] {
                return Err(format!(
                    "track timestamps must strictly increase: {} <= {}",
                    t,
                    times[i - 1]
                ));
            }
        }
        let mut values = Vec::with_capacity(percentages.len());
        for (i, &pct) in percentages.iter().enumerate() {
            if !pct.is_finite() || !(0.0..=100.0).contains(&pct) {
                return Err(format!("track percentage out of range at index {i}: {pct}"));
            }
            values.push(pct / 100.0);
        }
        Ok(Self { times, values })
    }

    /// Last sample timestamp on the track's time axis (ms).
    pub fn end_ms(&self) -> f32 {
        *self.times.last().unwrap_or(&0.0)
    }

    /// Evaluates the track at elapsed milliseconds `t`, clamping outside `[times[0], times[last]]`.
    pub fn sample(&self, t: f32) -> f32 {
        if !t.is_finite() || t <= self.times[0] {
            return self.values[0];
        }
        for i in 1..self.times.len() {
            let t1 = self.times[i];
            if t <= t1 {
                let t0 = self.times[i - 1];
                let k = ((t - t0) / (t1 - t0)).clamp(0.0, 1.0);
                let v0 = self.values[i - 1];
                let v1 = self.values[i];
                return v0 + (v1 - v0) * k;
            }
        }
        *self.values.last().unwrap_or(&1.0)
    }
}

/// Expected MODE drawer item order in `cluster-motion.json`, matching `ClusterView`'s indices.
const EXPECTED_ITEMS: [&str; VIEW_COUNT] =
    ["Anzeigen", "Minimal", "Personal", "Navigation", "Fahrhilfen"];

/// Validated `timing` block from `assets/cockpit/cluster-motion.json`, paired with the upper
/// cluster's body rectangle derived from the loaded artwork layers.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(try_from = "RawTiming")]
pub struct Timing {
    /// Right configurable pane rectangle in scene units (`[1700, 132, 800, 480]`).
    pub pane: Rect,
    /// MODE drawer clip rectangle in scene units (`[2233⅓, 132, 266⅔, 480]`).
    pub drawer: Rect,
    /// Full upper-cluster body rectangle (`dark-left ∪ pane`), populated during artwork loading.
    pub body: Rect,
    /// Pre-start header bar rectangle (`pre-background[1..3]`), populated during artwork loading.
    pub header: Rect,
    /// Per-row left-brick progress curves for the MODE drawer.
    pub left_progress: [Track; DRAWER_ROWS],
    /// Per-row right-brick start delays (ms) for the MODE drawer.
    pub right_delay: [f32; DRAWER_ROWS],
    /// Per-row `[left, right]` brick shade indices for the MODE drawer.
    pub drawer_colors: [[BrickColor; 2]; DRAWER_ROWS],
    /// Highlight selection bar glide curve (duration from `glideMs`'s last sample).
    pub glide: Track,
    /// 10×6 brick shade indices for the view-change mosaic and ignition sweep.
    pub tile_colors: [[BrickColor; MOSAIC_COLS]; DRAWER_ROWS],
    /// 10×6 per-tile start delays (ms) for the view-change mosaic.
    pub delay_ms: [[f32; MOSAIC_COLS]; DRAWER_ROWS],
    /// Per-row wake offsets (ms) for the ignition sweep.
    pub wake_offsets: [f32; DRAWER_ROWS],
}

impl Timing {
    /// Attaches and validates the full upper-cluster body rectangle (`left_pane ∪ self.pane`) and
    /// top header bar rectangle (`header`).
    pub fn with_bounds(mut self, left_pane: Rect, header: Rect) -> Result<Self, String> {
        if !left_pane.is_positive() || left_pane.min.x >= self.pane.min.x {
            return Err(format!(
                "invalid left cluster pane {left_pane:?} relative to right pane {:?}",
                self.pane
            ));
        }
        if !header.is_positive() {
            return Err(format!("invalid cluster header rectangle: {header:?}"));
        }
        self.body = left_pane.union(self.pane);
        self.header = header;
        Ok(self)
    }

    /// MODE drawer opening/closing duration derived from `drawerMs`'s last sample.
    pub fn drawer_duration(&self) -> Duration {
        ms_to_duration(self.left_progress[0].end_ms())
    }

    /// Highlight glide duration derived from `glideMs`'s last sample.
    pub fn glide_duration(&self) -> Duration {
        ms_to_duration(self.glide.end_ms())
    }

    /// Top/bottom highlight wrap duration (`66 ms` second-bar offset + `glide_duration`).
    pub fn wrap_duration(&self) -> Duration {
        WRAP_SECOND_BAR_OFFSET + self.glide_duration()
    }

    /// Width of one right-pane brick in scene units (`pane.width() / 6`).
    pub fn brick_width(&self) -> f32 {
        self.pane.width() / MOSAIC_COLS as f32
    }

    /// Height of one brick row in scene units (`pane.height() / 10`).
    pub fn brick_height(&self) -> f32 {
        self.pane.height() / DRAWER_ROWS as f32
    }

    /// Width of one left-pane ignition sweep column (`(pane.min.x - body.min.x) / 4`).
    pub fn left_sweep_width(&self) -> f32 {
        (self.pane.min.x - self.body.min.x) / LEFT_SWEEP_COLS as f32
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawTiming {
    unit: String,
    pane: [f32; 4],
    drawer: [f32; 4],
    items: Vec<String>,
    drawer_ms: Vec<f32>,
    left_progress: Vec<Vec<f32>>,
    right_delay: Vec<f32>,
    drawer_colors: Vec<String>,
    glide_ms: Vec<f32>,
    glide_progress: Vec<f32>,
    tile_colors: Vec<String>,
    delay_ms: Vec<Vec<f32>>,
    wake_offsets: Vec<f32>,
}

impl TryFrom<RawTiming> for Timing {
    type Error = String;

    fn try_from(raw: RawTiming) -> Result<Self, Self::Error> {
        if raw.unit != "ms" {
            return Err(format!("unsupported timing unit {:?}, expected \"ms\"", raw.unit));
        }
        let pane = parse_rect("pane", raw.pane)?;
        let drawer = parse_rect("drawer", raw.drawer)?;
        if raw.items != EXPECTED_ITEMS {
            return Err(format!("expected drawer items {EXPECTED_ITEMS:?}, got {:?}", raw.items));
        }

        let left_progress =
            parse_rows::<_, _, DRAWER_ROWS>("leftProgress", raw.left_progress, |row| {
                Track::from_percentages(raw.drawer_ms.clone(), &row)
            })?;
        let right_delay = parse_nonneg_array::<DRAWER_ROWS>("rightDelay", raw.right_delay)?;
        let drawer_end = left_progress[0].end_ms();
        let max_right_end =
            right_delay.iter().copied().fold(0.0_f32, f32::max) + DRAWER_RIGHT_SLIDE_MS;
        if drawer_end < max_right_end.max(DRAWER_FADE_END_MS) {
            return Err(format!(
                "drawerMs end ({drawer_end} ms) finishes before right bricks/fades ({:.1} ms)",
                max_right_end.max(DRAWER_FADE_END_MS)
            ));
        }

        let drawer_colors =
            parse_rows::<_, _, DRAWER_ROWS>("drawerColors", raw.drawer_colors, |s| {
                parse_color_digits::<2>(&s)
            })?;
        let glide = Track::from_percentages(raw.glide_ms, &raw.glide_progress)?;
        let tile_colors = parse_rows::<_, _, DRAWER_ROWS>("tileColors", raw.tile_colors, |s| {
            parse_color_digits::<MOSAIC_COLS>(&s)
        })?;
        let delay_ms = parse_rows::<_, _, DRAWER_ROWS>("delayMs", raw.delay_ms, |row| {
            parse_nonneg_array::<MOSAIC_COLS>("delayMs row", row)
        })?;
        let max_delay = delay_ms.iter().flatten().copied().fold(0.0_f32, f32::max);
        let change_ms = duration_ms(CHANGE_DURATION);
        if max_delay + MOSAIC_TILE_MS > change_ms {
            return Err(format!(
                "CHANGE_DURATION ({change_ms} ms) is shorter than max delayMs ({max_delay}) + tile time ({MOSAIC_TILE_MS})"
            ));
        }
        let wake_offsets = parse_nonneg_array::<DRAWER_ROWS>("wakeOffsets", raw.wake_offsets)?;

        Ok(Timing {
            pane,
            drawer,
            body: pane,
            header: pane,
            left_progress,
            right_delay,
            drawer_colors,
            glide,
            tile_colors,
            delay_ms,
            wake_offsets,
        })
    }
}

fn parse_rect(name: &str, [x, y, w, h]: [f32; 4]) -> Result<Rect, String> {
    if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
        return Err(format!("invalid {name} rectangle: [{x}, {y}, {w}, {h}]"));
    }
    Ok(Rect::from_min_size(pos2(x, y), vec2(w, h)))
}

fn parse_nonneg_array<const N: usize>(name: &str, values: Vec<f32>) -> Result<[f32; N], String> {
    let arr: [f32; N] = values
        .try_into()
        .map_err(|v: Vec<f32>| format!("expected {N} entries in {name}, got {}", v.len()))?;
    for (i, &v) in arr.iter().enumerate() {
        if !v.is_finite() || v < 0.0 {
            return Err(format!("invalid {name}[{i}]: {v}"));
        }
    }
    Ok(arr)
}

fn parse_color_digits<const N: usize>(s: &str) -> Result<[BrickColor; N], String> {
    let bytes = s.as_bytes();
    if bytes.len() != N {
        return Err(format!("expected {N} brick colour digits in {s:?}, got {}", bytes.len()));
    }
    let mut out = [BrickColor(0); N];
    for (i, &b) in bytes.iter().enumerate() {
        if !(b'0'..(b'0' + BRICK_COLORS as u8)).contains(&b) {
            return Err(format!("brick colour digit out of range 0..7 in {s:?} at {i}"));
        }
        out[i] = BrickColor(b - b'0');
    }
    Ok(out)
}

fn parse_rows<T, U, const N: usize>(
    name: &str,
    rows: Vec<T>,
    mut f: impl FnMut(T) -> Result<U, String>,
) -> Result<[U; N], String> {
    let arr: [T; N] = rows
        .try_into()
        .map_err(|v: Vec<T>| format!("expected {N} {name} rows, got {}", v.len()))?;
    let mut out = Vec::with_capacity(N);
    for item in arr {
        out.push(f(item)?);
    }
    out.try_into().map_err(|_| format!("expected {N} {name} rows"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoothstep_hits_endpoints_midpoint_and_clamps_gracefully() {
        assert_eq!(smooth(-10.0, 0.0, 100.0), 0.0);
        assert_eq!(smooth(0.0, 0.0, 100.0), 0.0);
        assert!((smooth(50.0, 0.0, 100.0) - 0.5).abs() < 1e-6);
        assert!((smooth(25.0, 0.0, 100.0) - 0.15625).abs() < 1e-6);
        assert!((smooth(75.0, 0.0, 100.0) - 0.84375).abs() < 1e-6);
        assert_eq!(smooth(100.0, 0.0, 100.0), 1.0);
        assert_eq!(smooth(250.0, 0.0, 100.0), 1.0);
        assert_eq!(smooth(f32::NAN, 0.0, 100.0), 0.0);
        assert_eq!(smooth(10.0, 10.0, 10.0), 0.0);
        assert_eq!(smooth(11.0, 10.0, 10.0), 1.0);
    }

    #[test]
    fn track_interpolates_piecewise_linearly_and_clamps_endpoints() {
        let track = Track::from_percentages(vec![0.0, 100.0, 200.0], &[0.0, 50.0, 100.0]).unwrap();
        assert_eq!(track.sample(-25.0), 0.0);
        assert_eq!(track.sample(0.0), 0.0);
        assert!((track.sample(50.0) - 0.25).abs() < 1e-6);
        assert!((track.sample(100.0) - 0.5).abs() < 1e-6);
        assert!((track.sample(150.0) - 0.75).abs() < 1e-6);
        assert_eq!(track.sample(200.0), 1.0);
        assert_eq!(track.sample(999.0), 1.0);
        assert_eq!(track.sample(f32::NAN), 0.0);
        assert_eq!(track.end_ms(), 200.0);
    }

    #[test]
    fn malformed_tracks_and_color_digits_are_rejected() {
        assert!(Track::from_percentages(vec![0.0], &[0.0]).is_err(), "too short");
        assert!(Track::from_percentages(vec![0.0, 100.0], &[0.0]).is_err(), "length mismatch");
        assert!(Track::from_percentages(vec![100.0, 100.0], &[0.0, 100.0]).is_err(), "non-inc");
        assert!(Track::from_percentages(vec![0.0, 100.0], &[0.0, 101.0]).is_err(), "over 100");
        assert!(Track::from_percentages(vec![-1.0, 100.0], &[0.0, 100.0]).is_err(), "neg time");
        assert_eq!(parse_color_digits::<2>("07").unwrap(), [BrickColor(0), BrickColor(7)]);
        assert!(parse_color_digits::<2>("08").is_err(), "digit 8");
        assert!(parse_color_digits::<2>("1").is_err(), "short");
        assert!(parse_color_digits::<2>("1a").is_err(), "non-digit");
    }

    #[test]
    fn malformed_timing_tables_are_rejected_and_durations_derive_from_axes() {
        let embedded = include_str!("../../../assets/cockpit/cluster-motion.json");
        let parsed: serde_json::Value = serde_json::from_str(embedded).unwrap();
        let valid_timing = serde_json::to_string(&parsed["timing"]).unwrap();
        let timing: Timing = serde_json::from_str(&valid_timing).unwrap();
        assert_eq!(timing.drawer_duration(), Duration::from_millis(770));
        assert_eq!(timing.glide_duration(), Duration::from_millis(183));
        assert_eq!(timing.wrap_duration(), Duration::from_millis(249));
        assert_eq!(timing.drawer_colors[0], [BrickColor(1), BrickColor(2)]);
        assert_eq!(
            timing.tile_colors[0],
            [
                BrickColor(2),
                BrickColor(1),
                BrickColor(3),
                BrickColor(0),
                BrickColor(2),
                BrickColor(3),
            ]
        );
        assert_eq!(timing.delay_ms[6][0], 0.0);
        assert_eq!(timing.wake_offsets[5], 0.0);

        let bad_items = valid_timing.replace("Navigation", "Other");
        assert!(serde_json::from_str::<Timing>(&bad_items).is_err());

        let bad_unit = valid_timing.replace(r#""unit":"ms""#, r#""unit":"s""#);
        assert!(serde_json::from_str::<Timing>(&bad_unit).is_err());

        let bad_color = valid_timing.replace(r#""12""#, r#""18""#);
        assert!(serde_json::from_str::<Timing>(&bad_color).is_err());

        let short_delay = valid_timing.replace(r#"[86,112,54,30,92,58]"#, r#"[86,112,54,30,92]"#);
        assert!(serde_json::from_str::<Timing>(&short_delay).is_err());

        let bad_track = valid_timing.replace(r#"[0,33,66,100,133,166,183]"#, r#"[0,33,66]"#);
        assert!(serde_json::from_str::<Timing>(&bad_track).is_err());

        // Tile delay exceeding CHANGE_DURATION - 927 ms (123 ms) must be rejected.
        let overlong_mosaic = valid_timing.replace("123", "124");
        assert_ne!(overlong_mosaic, valid_timing);
        assert!(serde_json::from_str::<Timing>(&overlong_mosaic).is_err());

        // Right-brick delay exceeding drawerMs end - 355 ms (415 ms) must be rejected.
        let overlong_drawer = valid_timing.replace("215", "450");
        assert_ne!(overlong_drawer, valid_timing);
        assert!(serde_json::from_str::<Timing>(&overlong_drawer).is_err());
    }

    #[test]
    fn timeline_sleeps_on_plateaus_animates_in_active_windows_and_finishes_cleanly() {
        let t0 = Instant::now();
        let continuous = Timeline::start(t0, Schedule::continuous(Duration::from_millis(250)));
        assert_eq!(continuous.next_change(t0), Some(Duration::ZERO));
        assert_eq!(continuous.next_change(t0 + Duration::from_millis(249)), Some(Duration::ZERO));
        assert_eq!(continuous.next_change(t0 + Duration::from_millis(250)), None);
        assert_eq!(
            continuous.ended_at(t0 + Duration::from_millis(250)),
            Some(t0 + Duration::from_millis(250))
        );

        let windowed = Timeline::start(t0, Schedule::windowed(4000, &[(1000, 1200), (3000, 3500)]));
        assert_eq!(windowed.next_change(t0), Some(Duration::from_millis(1000)));
        assert_eq!(
            windowed.next_change(t0 + Duration::from_millis(400)),
            Some(Duration::from_millis(600))
        );
        assert_eq!(windowed.next_change(t0 + Duration::from_millis(1000)), Some(Duration::ZERO));
        assert_eq!(windowed.next_change(t0 + Duration::from_millis(1199)), Some(Duration::ZERO));
        assert_eq!(
            windowed.next_change(t0 + Duration::from_millis(1200)),
            Some(Duration::from_millis(1800))
        );
        assert_eq!(windowed.next_change(t0 + Duration::from_millis(3200)), Some(Duration::ZERO));
        assert_eq!(
            windowed.next_change(t0 + Duration::from_millis(3500)),
            Some(Duration::from_millis(500))
        );
        assert_eq!(windowed.next_change(t0 + Duration::from_millis(4000)), None);
        assert_eq!(
            windowed.ended_at(t0 + Duration::from_millis(4000)),
            Some(t0 + Duration::from_millis(4000))
        );

        // Unsorted and overlapping windows sleep to the earliest upcoming start and stay active
        // across the union of overlapping ranges.
        let overlapping =
            Timeline::start(t0, Schedule::windowed(500, &[(250, 350), (100, 200), (150, 220)]));
        assert_eq!(overlapping.next_change(t0), Some(Duration::from_millis(100)));
        assert_eq!(overlapping.next_change(t0 + Duration::from_millis(200)), Some(Duration::ZERO));
        assert_eq!(
            overlapping.next_change(t0 + Duration::from_millis(220)),
            Some(Duration::from_millis(30))
        );
        assert_eq!(
            overlapping.next_change(t0 + Duration::from_millis(350)),
            Some(Duration::from_millis(150))
        );

        // Degenerate empty/inverted windows are ignored and windows extending past duration stay
        // bounded by `schedule.duration`.
        let edge_cases =
            Timeline::start(t0, Schedule::windowed(300, &[(50, 50), (120, 80), (200, 900)]));
        assert_eq!(edge_cases.next_change(t0), Some(Duration::from_millis(200)));
        assert_eq!(edge_cases.next_change(t0 + Duration::from_millis(250)), Some(Duration::ZERO));
        assert_eq!(edge_cases.next_change(t0 + Duration::from_millis(300)), None);
    }
}
