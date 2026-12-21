//! Pure state machine for the 12-inch upper instrument cluster's animations.
//!
//! Tracks the selected right-pane view, the MODE drawer's open/close state and idle auto-apply
//! timer, the highlight bar's interruptible glide and top/bottom wrap, the 6×10 mosaic view
//! change, the ignition reveal, and the Dark blackout endpoint. Every method takes an explicit
//! `Instant` so all transitions, interruptions and endpoints are deterministic and unit-tested.

pub mod compose;
mod personal;
pub mod startup;
pub mod timing;

use std::time::{Duration, Instant};

use crate::dashboard::UpperDisplay;
use crate::dashboard::art::{Artwork, MotionRecipe};
use crate::events::{InputEvent, Key, KeyAction, Rotary, WheelButton};

pub use self::compose::{
    AccDistance, ClusterView, HeaderBrickShade, Op, Paint, ReadingGroup, Scene, Telltales,
};
use self::compose::{
    RevealOrigin, SelectionBar, drawer_pass, personal_dissolve_frame, required_layers,
    reveal_frame, steady_asleep, steady_cluster, theme_change_frame, view_change_frame, wrap_bars,
};
use self::startup::{
    PRE_START_SPLASH_SCHEDULE, SELF_TEST_SCHEDULE, apply_self_test, check_bulbs_recipe,
    check_pre_start_order, check_welcome_order, pre_start_splash_frame, steady_pre_start,
};
use self::timing::{
    CHANGE_DURATION, REVEAL_DURATION, Schedule, Timeline, Timing, VIEW_COUNT, duration_ms,
};

/// The cluster fades new Personal selections in over a quarter of a second after confirmation.
const PERSONAL_FADE: Duration = Duration::from_millis(250);

/// Idle time after the last MODE notch before the drawer applies the highlighted view.
pub const MENU_TIMEOUT: Duration = Duration::from_secs(4);
/// Display time of the temporary ACC following-distance callout (`Abstandsregelung`).
pub const ACC_CALLOUT_DURATION: Duration = Duration::from_secs(4);

/// Verifies that `art` supplies every layer the upper-panel composer emits, that `pre-start.json`
/// `drawOrder` and `welcomeOrder` plus `cluster-motion.json`'s `recipes.bulbs` match the startup
/// composer, and that `timing.pane` matches `lvds-navigation`. Called from `Dashboard::new` so
/// `art` stays independent of `motion::compose`.
pub fn check(art: &Artwork) -> Result<(), String> {
    if art.motion_timing.pane != art.navigation {
        return Err(format!(
            "cluster-motion.json: timing.pane {:?} does not match lvds-navigation {:?}",
            art.motion_timing.pane, art.navigation
        ));
    }
    if let Some(id) = required_layers().find(|id| art.layer(id).is_empty()) {
        return Err(format!("missing or empty upper-panel layer {id}"));
    }
    if art.personal.slot_rects() != personal::slot_rects(art.navigation)
        || art.personal.divider != "personal-divider"
    {
        return Err("personal-widgets.json: slots or divider do not match the cluster pane".into());
    }
    crate::dashboard::cluster::check_artwork(art)?;
    crate::dashboard::hatch::check(art)?;
    check_pre_start_order(&art.pre_start)?;
    check_welcome_order(&art.welcome_order)?;
    check_bulbs_recipe(art.recipe(MotionRecipe::Bulbs))
}

/// State of the upper cluster's animations and selected view.
#[derive(Clone, Debug)]
pub struct ClusterMotion {
    view: ClusterView,
    personal: Option<personal::Selection>,
    /// View confirmed while a `Reveal` or `Change` transition is already running; started as a
    /// `Change` once that transition finishes so nothing pops mid-transition.
    pending_view: Option<ClusterView>,
    blackout: bool,
    acc_distance: AccDistance,
    acc_callout: Option<Instant>,
    last_upper: Option<UpperDisplay>,
    drawer: Option<Drawer>,
    highlight: Highlight,
    /// Full-panel transition in flight (pre-start splash, ignition reveal, mosaic view change and
    /// theme change are mutually exclusive).
    transition: Option<Transition>,
    /// Post-`START` bulb-check and oil/service status card schedule (runs concurrently alongside
    /// the 2050 ms reveal until 7200 ms so MODE and theme changes stay responsive).
    self_test: Option<Timeline>,
}

#[derive(Clone, Copy, Debug)]
enum Drawer {
    Opening { started: Instant, start_u: Duration, idle_deadline: Instant },
    Open { idle_deadline: Instant },
    Closing { started: Instant, start_u: Duration },
}

#[derive(Clone, Copy, Debug)]
struct Highlight {
    target: ClusterView,
    motion: Option<HighlightMotion>,
}

#[derive(Clone, Copy, Debug)]
struct HighlightMotion {
    kind: HighlightKind,
    timeline: Timeline,
}

#[derive(Clone, Copy, Debug)]
enum HighlightKind {
    Glide { from: f32, to: f32 },
    Wrap { reverse: bool },
}

impl HighlightMotion {
    fn start(kind: HighlightKind, started: Instant, timing: &Timing) -> Self {
        let duration = match kind {
            HighlightKind::Glide { .. } => timing.glide_duration(),
            HighlightKind::Wrap { .. } => timing.wrap_duration(),
        };
        Self { kind, timeline: Timeline::start(started, Schedule::continuous(duration)) }
    }
}

#[derive(Clone, Copy, Debug)]
struct Transition {
    kind: TransitionKind,
    timeline: Timeline,
}

#[derive(Clone, Copy, Debug)]
enum TransitionKind {
    PreStartSplash,
    Reveal { origin: RevealOrigin },
    Change { from: ClusterView, to: ClusterView },
    ThemeChange,
    Personal { from: personal::Selection },
}

impl Transition {
    const fn start(kind: TransitionKind, started: Instant) -> Self {
        let schedule = match kind {
            TransitionKind::PreStartSplash => PRE_START_SPLASH_SCHEDULE,
            TransitionKind::Personal { .. } => Schedule::continuous(PERSONAL_FADE),
            TransitionKind::Reveal { .. } => Schedule::continuous(REVEAL_DURATION),
            TransitionKind::Change { .. } | TransitionKind::ThemeChange => {
                Schedule::continuous(CHANGE_DURATION)
            }
        };
        Self { kind, timeline: Timeline::start(started, schedule) }
    }
}

impl Default for ClusterMotion {
    fn default() -> Self {
        Self {
            view: ClusterView::Navigation,
            personal: None,
            pending_view: None,
            blackout: false,
            acc_distance: AccDistance::default(),
            acc_callout: None,
            last_upper: None,
            drawer: None,
            highlight: Highlight { target: ClusterView::Navigation, motion: None },
            transition: None,
            self_test: None,
        }
    }
}

impl ClusterMotion {
    /// Currently active right-pane view.
    pub fn view(&self) -> ClusterView {
        self.view
    }

    /// Whether the cluster's Dark blackout endpoint is active.
    pub fn is_blackout(&self) -> bool {
        self.blackout
    }

    /// Selected Adaptive Cruise Control target following distance.
    pub fn acc_distance(&self) -> AccDistance {
        self.acc_distance
    }

    /// Active view target on the cluster (`Minimal` while Dark blackout is active).
    const fn displayed_view(&self) -> ClusterView {
        if self.blackout { ClusterView::Minimal } else { self.view }
    }

    /// Observes the current [`UpperDisplay`] at `now`.
    ///
    /// The first observation sets the baseline without animating (so `--start` / `--attach` open
    /// directly in steady `Cluster`). Entering `Cluster` thereafter starts the ignition reveal;
    /// leaving `Cluster` clears the drawer, transition, pending view and blackout while keeping
    /// the selected view for the rest of the run.
    pub fn observe(&mut self, upper: UpperDisplay, now: Instant) {
        let Some(prev) = self.last_upper else {
            self.last_upper = Some(upper);
            return;
        };
        if prev == upper {
            return;
        }
        self.last_upper = Some(upper);
        self.blackout = false;
        let prev_transition = self.clear_animations();
        match upper {
            UpperDisplay::Dark => {}
            UpperDisplay::PreStart => {
                // Waking from asleep (`Dark -> PreStart`) plays the 3 s Citroën welcome splash
                // and header brick wipe; switching the ignition off (`Cluster -> PreStart`) goes
                // straight to the steady brake+START prompt.
                if prev == UpperDisplay::Dark {
                    self.transition = Some(Transition::start(TransitionKind::PreStartSplash, now));
                }
            }
            UpperDisplay::Cluster => {
                let origin = match prev {
                    UpperDisplay::Dark => RevealOrigin::Asleep,
                    UpperDisplay::PreStart | UpperDisplay::Cluster => match prev_transition {
                        Some(Transition { kind: TransitionKind::PreStartSplash, timeline }) => {
                            RevealOrigin::PreStart { splash_ms: timeline.elapsed_ms(now) }
                        }
                        _ => RevealOrigin::STEADY_PRE_START,
                    },
                };
                self.transition = Some(Transition::start(TransitionKind::Reveal { origin }, now));
                self.self_test = Some(Timeline::start(now, SELF_TEST_SCHEDULE));
            }
        }
    }

    /// Applies the BSI's `BLACK_PANEL` state at `now` while the cluster is lit, playing the
    /// 1050 ms mosaic transition between the active view and `Minimal` whenever the state flips.
    pub fn set_blackout(&mut self, active: bool, now: Instant) -> bool {
        let target = self.last_upper == Some(UpperDisplay::Cluster) && active;
        if self.blackout == target {
            return false;
        }
        let from = self.displayed_view();
        self.blackout = target;
        let to = self.displayed_view();
        self.clear_animations();
        if from != to {
            self.transition = Some(Transition::start(TransitionKind::Change { from, to }, now));
        }
        true
    }

    /// Plays the 1050 ms mosaic brick wipe for a live cluster colour-theme change at `now` when
    /// the cluster is lit, not in Dark blackout, and no reveal or view change is currently active.
    pub fn trigger_theme_change(&mut self, now: Instant) {
        self.finish_transition(now);
        if self.last_upper == Some(UpperDisplay::Cluster)
            && !self.blackout
            && matches!(
                self.transition,
                None | Some(Transition { kind: TransitionKind::ThemeChange, .. })
            )
        {
            self.transition = Some(Transition::start(TransitionKind::ThemeChange, now));
        }
    }

    /// Reacts to cluster-owned steering-wheel inputs (`MODE` roller, `ModeOk`, and ACC distance
    /// `DriverAssist`) at `now`. Display blackout is owned by the BSI and synced via
    /// [`Self::set_blackout`]. Returns `true` when the cluster state changed.
    pub fn apply(&mut self, event: &InputEvent, now: Instant, timing: &Timing) -> bool {
        self.advance(now, timing);
        if self.last_upper != Some(UpperDisplay::Cluster) {
            return false;
        }
        match *event {
            InputEvent::Key {
                key: Key::Wheel(WheelButton::DriverAssist),
                action: KeyAction::Press,
            } if !self.blackout => {
                self.acc_distance = self.acc_distance.next();
                self.acc_callout = Some(now + ACC_CALLOUT_DURATION);
                true
            }
            InputEvent::Rotate { rotary: Rotary::Mode, steps } if steps != 0 && !self.blackout => {
                self.on_mode_notch(steps, now, timing);
                true
            }
            InputEvent::Key { key: Key::Wheel(WheelButton::ModeOk), action: KeyAction::Press }
                if !self.blackout =>
            {
                if matches!(self.drawer, Some(Drawer::Opening { .. } | Drawer::Open { .. })) {
                    self.confirm(now, timing);
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    // Keep the target stable during a dissolve. The latest CAN snapshot is applied afterwards.
    fn personal_scene(&mut self, scene: Scene, now: Instant) -> Scene {
        if self.view != ClusterView::Personal {
            self.personal = None;
            return scene;
        }
        if let Some(target) = &mut self.personal
            && scene.personal != target.widgets
            && matches!(self.transition.map(|t| t.kind), Some(TransitionKind::Personal { .. }))
        {
            // A queued OK can precede the first Window frame or switch off the old feed.
            // Accept a late picture, but keep the last one if video is withdrawn.
            if scene.feed == Some(nac_vuc::can::ClusterDisplayMode::Window) {
                target.feed = scene.feed;
            }
            return Scene { personal: target.widgets, feed: target.feed, ..scene };
        }
        let next = personal::Selection { widgets: scene.personal, feed: scene.feed };
        if let Some(from) = self.personal.replace(next)
            && from.widgets != next.widgets
            && self.transition.is_none()
        {
            self.transition = Some(Transition::start(TransitionKind::Personal { from }, now));
        }
        scene
    }

    /// Advances active timers and drops finished animations at `now`, returning the ordered
    /// display list for the upper instrument panel.
    pub fn frame(&mut self, now: Instant, scene: Scene, timing: &Timing) -> Vec<Op> {
        self.advance(now, timing);
        let upper = self.last_upper.unwrap_or(UpperDisplay::Dark);
        match upper {
            UpperDisplay::Dark => steady_asleep(),
            UpperDisplay::PreStart => match self.transition {
                Some(Transition { kind: TransitionKind::PreStartSplash, timeline }) => {
                    pre_start_splash_frame(timeline.elapsed_ms(now), scene.telltales.brake, timing)
                }
                _ => steady_pre_start(scene.telltales.brake),
            },
            UpperDisplay::Cluster => {
                let active_view = self.displayed_view();
                let scene =
                    Scene { acc_callout: self.acc_callout.is_some() && !self.blackout, ..scene };
                let scene = if self.blackout { scene } else { self.personal_scene(scene, now) };
                let mut ops = match self.transition {
                    Some(Transition { kind: TransitionKind::Reveal { origin }, timeline }) => {
                        reveal_frame(origin, timeline.elapsed_ms(now), active_view, scene, timing)
                    }
                    Some(Transition { kind: TransitionKind::Change { from, to }, timeline }) => {
                        view_change_frame(from, to, timeline.elapsed_ms(now), scene, timing)
                    }
                    Some(Transition { kind: TransitionKind::ThemeChange, timeline }) => {
                        theme_change_frame(active_view, timeline.elapsed_ms(now), scene, timing)
                    }
                    Some(Transition { kind: TransitionKind::Personal { from }, timeline }) => {
                        let progress = timeline.elapsed_ms(now) / duration_ms(PERSONAL_FADE);
                        let from = Scene { personal: from.widgets, feed: from.feed, ..scene };
                        personal_dissolve_frame(from, scene, progress, timing)
                    }
                    Some(Transition { kind: TransitionKind::PreStartSplash, .. }) | None => {
                        steady_cluster(active_view, scene, timing)
                    }
                };
                if let Some(self_test) = self.self_test {
                    apply_self_test(self_test.elapsed_ms(now), &mut ops);
                }
                if let Some(drawer) = self.drawer {
                    let u = duration_ms(drawer.progress(now, timing.drawer_duration()));
                    let closing = matches!(drawer, Drawer::Closing { .. });
                    let (bars, count) = self.selection_bars(now, timing);
                    drawer_pass(u, &bars[..count], closing, timing, &mut ops);
                }
                ops
            }
        }
    }

    /// When the next repaint is needed: `Some(Duration::ZERO)` while any active animation ramp or
    /// drawer motion is running, `Some(remaining)` while resting on a static plateau or open-drawer
    /// idle timeout, or `None` when completely idle.
    pub fn next_change(&self, now: Instant) -> Option<Duration> {
        // A queued view change starts as soon as the active transition finishes, so never sleep
        // past the transition boundary while `pending_view` is waiting to launch.
        let pending = self.pending_view.is_some().then_some(Duration::ZERO);
        let highlight = self.highlight.motion.and_then(|m| m.timeline.next_change(now));
        let drawer = match self.drawer {
            Some(Drawer::Opening { .. } | Drawer::Closing { .. }) => Some(Duration::ZERO),
            Some(Drawer::Open { idle_deadline }) => {
                Some(idle_deadline.saturating_duration_since(now))
            }
            None => None,
        };
        [
            self.transition.and_then(|t| t.timeline.next_change(now)),
            self.self_test.and_then(|t| t.next_change(now)),
            self.acc_callout.map(|at| at.saturating_duration_since(now)),
            pending,
            highlight,
            drawer,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn clear_animations(&mut self) -> Option<Transition> {
        self.drawer = None;
        self.personal = None;
        self.pending_view = None;
        self.acc_callout = None;
        self.self_test = None;
        self.highlight = Highlight { target: self.view, motion: None };
        self.transition.take()
    }

    fn on_mode_notch(&mut self, steps: i32, now: Instant, timing: &Timing) {
        let idle_deadline = now + MENU_TIMEOUT;
        let current = self.pending_view.unwrap_or(self.view);
        match self.drawer {
            None => {
                self.drawer =
                    Some(Drawer::Opening { started: now, start_u: Duration::ZERO, idle_deadline });
                self.highlight = Highlight { target: current, motion: None };
            }
            Some(drawer @ Drawer::Closing { .. }) => {
                let cur_u = drawer.progress(now, timing.drawer_duration());
                self.drawer = Some(Drawer::Opening { started: now, start_u: cur_u, idle_deadline });
                self.highlight = Highlight { target: current, motion: None };
            }
            Some(Drawer::Opening { started, start_u, .. }) => {
                self.drawer = Some(Drawer::Opening { started, start_u, idle_deadline });
                self.move_highlight(steps, now, timing);
            }
            Some(Drawer::Open { .. }) => {
                self.drawer = Some(Drawer::Open { idle_deadline });
                self.move_highlight(steps, now, timing);
            }
        }
    }

    fn move_highlight(&mut self, steps: i32, now: Instant, timing: &Timing) {
        let old = self.highlight.target;
        // Positive steps (scrolling up) move toward index 0 (Anzeigen); reduce modulo VIEW_COUNT
        // first so extreme step counts (e.g. i32::MIN) can never overflow.
        let count = VIEW_COUNT as i32;
        let offset = steps.rem_euclid(count);
        let new_target =
            ClusterView::from_index((old.index() as i32 - offset).rem_euclid(count) as usize);
        if new_target == old && self.highlight.motion.is_none() {
            return;
        }
        let kind = if old == ClusterView::Anzeigen && steps == 1 {
            HighlightKind::Wrap { reverse: false }
        } else if old == ClusterView::Fahrhilfen && steps == -1 {
            HighlightKind::Wrap { reverse: true }
        } else {
            let from = self.current_highlight_index(now, timing);
            HighlightKind::Glide { from, to: new_target.index() as f32 }
        };
        self.highlight = Highlight {
            target: new_target,
            motion: Some(HighlightMotion::start(kind, now, timing)),
        };
    }

    fn confirm(&mut self, at: Instant, timing: &Timing) {
        let chosen = self.highlight.target;
        let drawer_dur = timing.drawer_duration();
        let cur_u = self.drawer.map_or(drawer_dur, |d| d.progress(at, drawer_dur));
        self.drawer = (!cur_u.is_zero()).then_some(Drawer::Closing { started: at, start_u: cur_u });
        self.highlight = Highlight { target: chosen, motion: None };
        if self.transition.is_some() {
            // Keep the running Reveal or Change untouched so chrome/mosaic never pop; queue the
            // new view to start once the current transition ends.
            self.pending_view = (chosen != self.view).then_some(chosen);
        } else {
            self.pending_view = None;
            if chosen != self.view {
                self.transition = Some(Transition::start(
                    TransitionKind::Change { from: self.view, to: chosen },
                    at,
                ));
                self.view = chosen;
            }
        }
    }

    fn advance(&mut self, now: Instant, timing: &Timing) {
        let drawer_dur = timing.drawer_duration();
        if let Some(drawer) = self.drawer {
            match drawer {
                Drawer::Opening { idle_deadline, .. } | Drawer::Open { idle_deadline }
                    if now >= idle_deadline =>
                {
                    self.finish_transition(idle_deadline);
                    self.confirm(idle_deadline, timing);
                }
                Drawer::Opening { idle_deadline, .. }
                    if drawer.progress(now, drawer_dur) >= drawer_dur =>
                {
                    self.drawer = Some(Drawer::Open { idle_deadline });
                }
                Drawer::Opening { .. } | Drawer::Open { .. } | Drawer::Closing { .. } => {}
            }
        }
        if let Some(drawer @ Drawer::Closing { .. }) = self.drawer
            && drawer.progress(now, drawer_dur).is_zero()
        {
            self.drawer = None;
        }
        self.finish_transition(now);
        if self.self_test.is_some_and(|t| t.ended_at(now).is_some()) {
            self.self_test = None;
        }
        if self.highlight.motion.is_some_and(|m| m.timeline.ended_at(now).is_some()) {
            self.highlight.motion = None;
        }
        if self.acc_callout.is_some_and(|at| now >= at) {
            self.acc_callout = None;
        }
    }

    /// Completes any transition that ended by `at`, starting a queued `pending_view` change at
    /// that transition's exact end timestamp.
    fn finish_transition(&mut self, at: Instant) {
        if let Some(transition) = self.transition
            && let Some(ended_at) = transition.timeline.ended_at(at)
        {
            self.transition = None;
            if let Some(next) = self.pending_view.take()
                && next != self.view
            {
                let change = Transition::start(
                    TransitionKind::Change { from: self.view, to: next },
                    ended_at,
                );
                self.view = next;
                if change.timeline.ended_at(at).is_none() {
                    self.transition = Some(change);
                }
            }
        }
    }

    fn current_highlight_index(&self, now: Instant, timing: &Timing) -> f32 {
        match self.highlight.motion {
            None => self.highlight.target.index() as f32,
            Some(HighlightMotion { kind: HighlightKind::Glide { from, to }, timeline }) => {
                let g = timing.glide.sample(timeline.elapsed_ms(now));
                from + (to - from) * g
            }
            Some(HighlightMotion { kind: HighlightKind::Wrap { reverse }, timeline }) => {
                let bars = wrap_bars(timeline.elapsed_ms(now), reverse, timing);
                if bars[1].opacity >= bars[0].opacity { bars[1].index } else { bars[0].index }
            }
        }
    }

    fn selection_bars(&self, now: Instant, timing: &Timing) -> ([SelectionBar; 2], usize) {
        match self.highlight.motion {
            Some(HighlightMotion { kind: HighlightKind::Wrap { reverse }, timeline }) => {
                (wrap_bars(timeline.elapsed_ms(now), reverse, timing), 2)
            }
            Some(HighlightMotion { kind: HighlightKind::Glide { .. }, .. }) | None => {
                let bar =
                    SelectionBar { index: self.current_highlight_index(now, timing), opacity: 1.0 };
                ([bar, SelectionBar { index: 0.0, opacity: 0.0 }], 1)
            }
        }
    }
}

impl Drawer {
    fn progress(self, now: Instant, duration: Duration) -> Duration {
        match self {
            Drawer::Opening { started, start_u, .. } => {
                start_u.saturating_add(now.saturating_duration_since(started)).min(duration)
            }
            Drawer::Open { .. } => duration,
            Drawer::Closing { started, start_u } => {
                start_u.saturating_sub(now.saturating_duration_since(started))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::art::artwork;
    use crate::dashboard::motion::timing::{CHANGE_DURATION, REVEAL_DURATION};

    fn timing() -> &'static Timing {
        &artwork().motion_timing
    }

    fn mode_notch(steps: i32) -> InputEvent {
        InputEvent::Rotate { rotary: Rotary::Mode, steps }
    }

    fn mode_ok() -> InputEvent {
        InputEvent::Key { key: Key::Wheel(WheelButton::ModeOk), action: KeyAction::Press }
    }

    fn lit_cluster(t0: Instant) -> ClusterMotion {
        let mut m = ClusterMotion::default();
        m.observe(UpperDisplay::Cluster, t0);
        m
    }

    #[test]
    fn changing_one_personal_slot_dissolves_only_that_slot_for_250_ms() {
        use nac_cluster::PersonalWidget::{EngineTemp, Rpm, TripComputer};
        let now = Instant::now();
        let mut motion = lit_cluster(now);
        motion.view = ClusterView::Personal;
        let old = Scene {
            telltales: Telltales { brake: true, ..Telltales::default() },
            personal: [TripComputer, Rpm],
            ..Scene::default()
        };
        let new = Scene { personal: [TripComputer, EngineTemp], ..old };
        motion.frame(now, old, timing());
        motion.frame(now, new, timing());
        let mid = now + Duration::from_millis(125);
        assert_eq!(motion.next_change(mid), Some(Duration::ZERO));
        let ops = motion.frame(mid, new, timing());
        assert!(ops.iter().any(|op| op.paint == Paint::Layer("cl-brake") && op.opacity == 1.0));
        let opacity = |tile| {
            ops.iter()
                .filter_map(|op| match op.paint {
                    Paint::PersonalWidget { widget, .. } if tile == widget => Some(op.opacity),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let backgrounds = ops
            .iter()
            .filter(|op| op.paint == Paint::Group(&crate::dashboard::art::PERSONAL_BACKGROUND))
            .collect::<Vec<_>>();
        assert_eq!(backgrounds.len(), 1);
        assert_eq!(backgrounds[0].opacity, 1.0);
        assert_eq!(backgrounds[0].clip, Some(timing().pane));
        assert_eq!(opacity(TripComputer), [1.0]);
        assert_eq!(opacity(Rpm), [0.5]);
        assert_eq!(opacity(EngineTemp), [0.5]);
        assert_eq!(ops.iter().filter(|op| op.paint == Paint::Layer("personal-divider")).count(), 1);
        let end = now + Duration::from_millis(250);
        assert_eq!(
            motion.frame(end, new, timing()),
            steady_cluster(ClusterView::Personal, new, timing())
        );
        assert_eq!(motion.next_change(end), None);
    }

    #[test]
    fn a_second_selection_waits_for_the_first_dissolve_to_finish() {
        use nac_cluster::PersonalWidget::{Blank, EngineTemp, Rpm, TripComputer};
        let now = Instant::now();
        let mut motion = lit_cluster(now);
        motion.view = ClusterView::Personal;
        let old = Scene { personal: [TripComputer, Rpm], ..Scene::default() };
        let first = Scene { personal: [EngineTemp, Rpm], ..old };
        let latest = Scene { personal: [EngineTemp, Blank], ..old };
        motion.frame(now, old, timing());
        motion.frame(now, first, timing());
        let mut tiles = |ms| {
            motion
                .frame(now + Duration::from_millis(ms), latest, timing())
                .into_iter()
                .filter_map(|op| match op.paint {
                    Paint::PersonalWidget { widget, .. } => Some((widget, op.opacity)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(tiles(125), [(TripComputer, 0.5), (EngineTemp, 0.5), (Rpm, 1.0)]);
        assert_eq!(tiles(250), [(EngineTemp, 1.0), (Rpm, 1.0)]);
        assert_eq!(tiles(375), [(EngineTemp, 1.0), (Rpm, 0.5)]);
        assert_eq!(tiles(500), [(EngineTemp, 1.0)]);
    }

    #[test]
    fn a_queued_selection_keeps_the_last_window_until_its_own_fade_ends() {
        use nac_cluster::PersonalWidget::{Blank, EngineTemp, Navigation, Rpm};
        use nac_vuc::can::ClusterDisplayMode::Window;

        let now = Instant::now();
        let mut motion = lit_cluster(now);
        motion.view = ClusterView::Personal;
        let old = Scene { personal: [Navigation, Rpm], ..Scene::default() };
        let first = Scene { personal: [Navigation, EngineTemp], ..old };
        let latest = Scene { personal: [Blank, EngineTemp], ..old };
        motion.frame(now, old, timing());
        motion.frame(now, first, timing());
        // The Window picture arrives during the first fade and is withdrawn at the next OK.
        let live = Scene { feed: Some(Window), ..first };
        motion.frame(now + Duration::from_millis(50), live, timing());
        let mut opacity = |ms| {
            motion
                .frame(now + Duration::from_millis(ms), latest, timing())
                .into_iter()
                .find(|op| matches!(op.paint, Paint::Feed { .. }))
                .map(|op| op.opacity)
        };
        assert_eq!(opacity(125), Some(1.0));
        assert_eq!(opacity(250), Some(1.0));
        assert_eq!(opacity(375), Some(0.5));
        assert_eq!(opacity(500), None);
    }

    #[test]
    fn a_window_arriving_after_a_queued_selection_joins_the_running_fade() {
        use nac_cluster::PersonalWidget::{Blank, EngineTemp, Navigation, Rpm};
        use nac_vuc::can::ClusterDisplayMode::Window;

        let now = Instant::now();
        let mut motion = lit_cluster(now);
        motion.view = ClusterView::Personal;
        let old = Scene { personal: [Blank, Rpm], ..Scene::default() };
        let first = Scene { personal: [Navigation, Rpm], ..old };
        let queued = Scene { personal: [Navigation, EngineTemp], ..old };
        motion.frame(now, old, timing());
        motion.frame(now, first, timing());
        motion.frame(now + Duration::from_millis(50), queued, timing());
        let live = Scene { feed: Some(Window), ..queued };
        for (ms, alpha) in [(100, 0.4), (125, 0.5), (250, 1.0)] {
            let frame = motion.frame(now + Duration::from_millis(ms), live, timing());
            let feed = frame.iter().find(|op| matches!(op.paint, Paint::Feed { .. })).unwrap();
            assert_eq!(feed.opacity, alpha);
        }
    }

    #[test]
    fn embedded_artwork_passes_motion_consistency_check() {
        check(artwork()).expect("embedded artwork must satisfy cluster motion invariants");
    }

    #[test]
    fn first_observation_never_animates_and_ignition_starts_reveal() {
        let t = timing();
        let t0 = Instant::now();
        let scene = Scene {
            telltales: Telltales { brake: true, ..Telltales::default() },
            ..Scene::default()
        };

        // Starting directly in Cluster (e.g. --start) does not animate.
        let mut start_lit = ClusterMotion::default();
        start_lit.observe(UpperDisplay::Cluster, t0);
        assert_eq!(start_lit.next_change(t0), None);
        assert_eq!(
            start_lit.frame(t0, scene, t),
            steady_cluster(ClusterView::Navigation, scene, t)
        );

        // PreStart -> Cluster triggers the 2050 ms reveal plus the 7200 ms self-test schedule.
        let mut m = ClusterMotion::default();
        m.observe(UpperDisplay::PreStart, t0);
        assert_eq!(m.frame(t0, scene, t), steady_pre_start(true));
        let t_ign = t0 + Duration::from_millis(10);
        m.observe(UpperDisplay::Cluster, t_ign);
        assert_eq!(m.next_change(t_ign), Some(Duration::ZERO));
        // Mid-reveal includes sweep bricks, pre-start layers, and bulb-check lamps.
        let mid = m.frame(t_ign + Duration::from_millis(890), scene, t);
        assert!(mid.iter().any(|op| matches!(op.paint, Paint::Brick { .. })));
        assert!(mid.iter().any(|op| op.paint == Paint::Group(startup::TELL_TALES_GROUP)));
        assert!(
            mid.iter()
                .any(|op| op.paint == Paint::Recipe(crate::dashboard::art::MotionRecipe::SelfTest))
        );
        // At 2050 ms the reveal finishes while the self-test rests on its plateau until 3150 ms.
        let end_reveal = t_ign + REVEAL_DURATION;
        let at_reveal_end = m.frame(end_reveal, scene, t);
        assert!(
            at_reveal_end
                .iter()
                .any(|op| op.paint == Paint::Recipe(crate::dashboard::art::MotionRecipe::Service))
        );
        assert!(
            at_reveal_end.iter().any(|op| op.paint == Paint::Group(startup::SHORT_BULBS_GROUP))
        );
        assert!(
            at_reveal_end.iter().any(|op| op.paint == Paint::Layer(startup::COOLANT_BULB_LAYER))
        );
        assert!(!at_reveal_end.iter().any(|op| op.paint == Paint::Layer("speed-unit")));
        assert!(!at_reveal_end.iter().any(|op| op.paint == Paint::SpeedLimit));
        assert_eq!(m.next_change(end_reveal), Some(Duration::from_millis(1100)));
        // At 7200 ms the self-test finishes too, restoring `speed-unit` and `SpeedLimit` to match
        // steady Cluster.
        let end_self_test = t_ign + SELF_TEST_SCHEDULE.duration;
        let steady = steady_cluster(ClusterView::Navigation, scene, t);
        assert!(steady.iter().any(|op| op.paint == Paint::Layer("speed-unit")));
        assert!(steady.iter().any(|op| op.paint == Paint::SpeedLimit));
        assert_eq!(m.frame(end_self_test, scene, t), steady);
        assert_eq!(m.next_change(end_self_test), None);

        // Dark (asleep) -> Cluster also triggers reveal starting from lvds-navigation, not pre-start.
        let mut from_dark = ClusterMotion::default();
        from_dark.observe(UpperDisplay::Dark, t0);
        from_dark.observe(UpperDisplay::Cluster, t0 + Duration::from_millis(10));
        let early = from_dark.frame(t0 + Duration::from_millis(100), scene, t);
        assert!(early.iter().any(|op| op.paint == Paint::Layer("lvds-navigation")));
        assert!(!early.iter().any(|op| op.paint == Paint::Layer("pre-background")));
    }

    #[test]
    fn confirm_during_reveal_queues_view_change_without_popping_chrome_opacity() {
        let t = timing();
        let t0 = Instant::now();
        let scene = Scene::default();
        let mut m = ClusterMotion::default();
        m.observe(UpperDisplay::PreStart, t0);
        m.observe(UpperDisplay::Cluster, t0);

        // Open MODE drawer during reveal, move to Fahrhilfen, and confirm at t = 500 ms.
        assert!(m.apply(&mode_notch(1), t0 + Duration::from_millis(200), t));
        assert!(m.apply(&mode_notch(-1), t0 + Duration::from_millis(350), t));
        assert!(m.apply(&mode_ok(), t0 + Duration::from_millis(500), t));

        // Across the rest of the reveal, cl-header-art opacity must follow the reveal fade curve
        // (0 before 1450 ms, smoothly rising 1450..1800 ms, never jumping straight to 1.0 at 500 ms).
        let header_opacity = |ops: &[Op]| -> f32 {
            ops.iter()
                .find(|op| op.paint == Paint::Layer("cl-header-art"))
                .map_or(0.0, |op| op.opacity)
        };
        let mut prev = 0.0_f32;
        for ms in [500_u64, 700, 1000, 1450, 1600, 1750, 1800, 2049] {
            let ops = m.frame(t0 + Duration::from_millis(ms), scene, t);
            let opacity = header_opacity(&ops);
            assert!(opacity >= prev, "header opacity regressed at {ms} ms: {opacity} < {prev}");
            if ms < 1450 {
                assert_eq!(opacity, 0.0, "chrome must not pop lit at {ms} ms");
            } else if ms < 1800 {
                assert!(opacity < 1.0, "chrome must still be fading at {ms} ms: {opacity}");
            }
            prev = opacity;
        }

        // At 2050 ms the reveal finishes and hands off smoothly to the queued Change at t = 0
        // (self-test layers continue cleanly above the view change and hide `speed-unit` and
        // `SpeedLimit`).
        let t_handoff = t0 + REVEAL_DURATION;
        let handoff = m.frame(t_handoff, scene, t);
        let mut expected_handoff = steady_cluster(ClusterView::Navigation, scene, t);
        apply_self_test(duration_ms(REVEAL_DURATION), &mut expected_handoff);
        assert_eq!(handoff, expected_handoff);
        assert!(!handoff.iter().any(|op| op.paint == Paint::Layer("speed-unit")));
        assert!(!handoff.iter().any(|op| op.paint == Paint::SpeedLimit));
        assert_eq!(m.view(), ClusterView::Fahrhilfen);
        assert_eq!(m.next_change(t_handoff), Some(Duration::ZERO));

        // 400 ms into the queued view change, mosaic bricks sweep across the pane.
        let mid_change = m.frame(t_handoff + Duration::from_millis(400), scene, t);
        assert!(mid_change.iter().any(|op| matches!(op.paint, Paint::Brick { .. })));

        // At 2050 + 1050 ms the queued Change completes cleanly on Fahrhilfen (with self-test
        // still resting on its plateau until 3150 ms, then finishing at 7200 ms).
        let t_done = t_handoff + CHANGE_DURATION;
        let done = m.frame(t_done, scene, t);
        let mut expected_done = steady_cluster(ClusterView::Fahrhilfen, scene, t);
        apply_self_test(duration_ms(REVEAL_DURATION + CHANGE_DURATION), &mut expected_done);
        assert_eq!(done, expected_done);
        assert_eq!(m.next_change(t_done), Some(Duration::from_millis(50)));
        assert_eq!(
            m.frame(t0 + SELF_TEST_SCHEDULE.duration, scene, t),
            steady_cluster(ClusterView::Fahrhilfen, scene, t)
        );
        assert_eq!(m.next_change(t0 + SELF_TEST_SCHEDULE.duration), None);
    }

    #[test]
    fn ignition_toggle_mid_reveal_resets_to_pre_start_and_restarts_reveal() {
        let t = timing();
        let t0 = Instant::now();
        let scene = Scene {
            telltales: Telltales { brake: true, ..Telltales::default() },
            ..Scene::default()
        };
        let mut m = ClusterMotion::default();
        m.observe(UpperDisplay::PreStart, t0);
        m.observe(UpperDisplay::Cluster, t0 + Duration::from_millis(10));

        // Mid-reveal at +600 ms: toggle ignition off back to PreStart (no self-test, no splash).
        let t_off = t0 + Duration::from_millis(610);
        m.observe(UpperDisplay::PreStart, t_off);
        assert_eq!(m.frame(t_off, scene, t), steady_pre_start(true));
        assert_eq!(m.next_change(t_off), None);

        // Toggle ignition back on: starts a fresh 2050 ms reveal + 7200 ms self-test (suppressing
        // `pre-parking-brake` so `bulb-park` never double-draws over it).
        let t_on = t_off + Duration::from_millis(100);
        m.observe(UpperDisplay::Cluster, t_on);
        let start = m.frame(t_on, scene, t);
        let mut expected_start = steady_pre_start(true);
        apply_self_test(0.0, &mut expected_start);
        assert_eq!(start, expected_start);
        assert!(!start.iter().any(|op| op.paint == Paint::Layer("pre-parking-brake")));
        assert!(start.iter().any(|op| op.paint == Paint::Group(startup::TELL_TALES_GROUP)));
        assert_eq!(m.next_change(t_on), Some(Duration::ZERO));
        assert_eq!(
            m.frame(t_on + SELF_TEST_SCHEDULE.duration, scene, t),
            steady_cluster(ClusterView::Navigation, scene, t)
        );
        assert_eq!(m.next_change(t_on + SELF_TEST_SCHEDULE.duration), None);
    }

    #[test]
    fn dark_to_pre_start_plays_splash_sleeps_during_hold_and_interrupts_cleanly_on_start() {
        let t = timing();
        let t0 = Instant::now();
        let scene = Scene {
            telltales: Telltales { brake: true, ..Telltales::default() },
            ..Scene::default()
        };

        let mut m = ClusterMotion::default();
        m.observe(UpperDisplay::Dark, t0);
        let t_wake = t0 + Duration::from_millis(50);
        m.observe(UpperDisplay::PreStart, t_wake);
        // Sleeps cleanly across the 3 s static logo hold.
        let hold = Duration::from_millis(u64::from(PRE_START_SPLASH_SCHEDULE.active[0].0));
        assert_eq!(m.next_change(t_wake), Some(hold));
        let splash = m.frame(t_wake, scene, t);
        assert!(splash.iter().any(|op| op.paint == Paint::Group(startup::WELCOME_LAYERS)));
        assert!(!splash.iter().any(|op| op.paint == Paint::Layer("pre-message")));

        // Header brick wipe runs during 3000..4200 ms, finishing on steady_pre_start.
        assert_eq!(m.next_change(t_wake + hold), Some(Duration::ZERO));
        let t_done = t_wake + PRE_START_SPLASH_SCHEDULE.duration;
        assert_eq!(m.frame(t_done, scene, t), steady_pre_start(true));
        assert_eq!(m.next_change(t_done), None);

        // Pressing START at any point in the splash or header wipe continues cleanly from the
        // exact prior frame (plus self-test lamps, suppressing duplicate `pre-parking-brake`).
        for interrupt_ms in [1000_u64, 3200, 3500, 3650] {
            let mut interrupted = ClusterMotion::default();
            interrupted.observe(UpperDisplay::Dark, t0);
            interrupted.observe(UpperDisplay::PreStart, t_wake);
            let t_start = t_wake + Duration::from_millis(interrupt_ms);
            let mut expected = interrupted.frame(t_start, scene, t);
            apply_self_test(0.0, &mut expected);
            interrupted.observe(UpperDisplay::Cluster, t_start);
            let first = interrupted.frame(t_start, scene, t);
            assert_eq!(
                first, expected,
                "START at {interrupt_ms} ms must continue smoothly from the splash frame"
            );
            assert!(!first.iter().any(|op| op.paint == Paint::Layer("pre-parking-brake")));
            assert!(first.iter().any(|op| op.paint == Paint::Group(startup::TELL_TALES_GROUP)));
        }

        // Locking mid-splash clears the splash immediately.
        let t_lock = t_wake + Duration::from_millis(1000);
        let mut relocked = ClusterMotion::default();
        relocked.observe(UpperDisplay::Dark, t0);
        relocked.observe(UpperDisplay::PreStart, t_wake);
        relocked.observe(UpperDisplay::Dark, t_lock);
        assert_eq!(relocked.frame(t_lock, scene, t), steady_asleep());
        assert_eq!(relocked.next_change(t_lock), None);
    }

    #[test]
    fn blackout_while_drawer_is_open_clears_drawer_and_stops_repaints() {
        let t = timing();
        let t0 = Instant::now();
        let scene = Scene {
            telltales: Telltales { brake: true, door_open: true, ..Telltales::default() },
            ..Scene::default()
        };
        let mut m = lit_cluster(t0);

        // Open drawer and wait until it is resting open (awaiting idle timeout).
        assert!(m.apply(&mode_notch(1), t0, t));
        let t_open = t0 + t.drawer_duration();
        let _ = m.frame(t_open, scene, t);
        assert!(m.next_change(t_open).is_some());

        // Press Display while drawer is open: enters Dark with the 1050 ms mosaic wipe, drops
        // the drawer, settles at Minimal with live safety telltales, and stops repainting.
        let t_dark = t_open + Duration::from_millis(50);
        assert!(m.set_blackout(true, t_dark));
        assert!(m.is_blackout());
        assert!(m.drawer.is_none());
        assert_eq!(m.next_change(t_dark), Some(Duration::ZERO));
        let mid_dark = m.frame(t_dark + Duration::from_millis(400), scene, t);
        assert!(mid_dark.iter().any(|op| matches!(op.paint, Paint::Brick { .. })));
        let t_dark_done = t_dark + CHANGE_DURATION;
        let dark_ops = m.frame(t_dark_done, scene, t);
        assert_eq!(dark_ops, steady_cluster(ClusterView::Minimal, scene, t));
        assert!(dark_ops.iter().any(|op| op.paint == Paint::Layer("cl-brake")));
        assert!(dark_ops.iter().any(|op| op.paint == Paint::Layer("cl-doors")));
        assert_eq!(m.next_change(t_dark_done), None);

        // Toggling Display off plays the 1050 ms mosaic back to Navigation without reopening the
        // old drawer.
        let t_lit = t_dark_done + Duration::from_millis(100);
        assert!(m.set_blackout(false, t_lit));
        assert!(!m.is_blackout());
        assert_eq!(m.next_change(t_lit), Some(Duration::ZERO));
        let mid_lit = m.frame(t_lit + Duration::from_millis(400), scene, t);
        assert!(mid_lit.iter().any(|op| matches!(op.paint, Paint::Brick { .. })));
        let t_lit_done = t_lit + CHANGE_DURATION;
        assert_eq!(
            m.frame(t_lit_done, scene, t),
            steady_cluster(ClusterView::Navigation, scene, t)
        );
        assert_eq!(m.next_change(t_lit_done), None);
    }

    #[test]
    fn mode_notch_opens_glides_wraps_and_push_starts_view_change() {
        let t = timing();
        let drawer_dur = t.drawer_duration();
        let t0 = Instant::now();
        let scene = Scene::default();
        let mut m = lit_cluster(t0);

        // First notch opens drawer on current view (Navigation = 3) without moving highlight.
        assert!(m.apply(&mode_notch(1), t0, t));
        assert_eq!(m.next_change(t0), Some(Duration::ZERO));
        assert_eq!(m.highlight.target, ClusterView::Navigation);

        // Once open (770 ms), next_change waits for idle timeout (4 s - 770 ms).
        let t_open = t0 + drawer_dur;
        let _ = m.frame(t_open, scene, t);
        assert_eq!(m.next_change(t_open), Some(MENU_TIMEOUT - drawer_dur));

        // Scroll down (-1): Navigation (3) -> Fahrhilfen (4), starts 183 ms glide.
        assert!(m.apply(&mode_notch(-1), t_open, t));
        assert_eq!(m.highlight.target, ClusterView::Fahrhilfen);
        assert_eq!(m.next_change(t_open), Some(Duration::ZERO));

        // Interrupt mid-glide (at 90 ms) scrolling down again (-1): wraps Fahrhilfen -> Anzeigen.
        let t_mid = t_open + Duration::from_millis(90);
        assert!(m.apply(&mode_notch(-1), t_mid, t));
        assert_eq!(m.highlight.target, ClusterView::Anzeigen);
        assert!(matches!(
            m.highlight.motion,
            Some(HighlightMotion { kind: HighlightKind::Wrap { reverse: true }, .. })
        ));

        // After wrap completes (249 ms), scroll up (+1): forward wrap Anzeigen -> Fahrhilfen.
        let t_wrapped = t_mid + Duration::from_millis(250);
        let _ = m.frame(t_wrapped, scene, t);
        assert!(m.apply(&mode_notch(1), t_wrapped, t));
        assert_eq!(m.highlight.target, ClusterView::Fahrhilfen);
        assert!(matches!(
            m.highlight.motion,
            Some(HighlightMotion { kind: HighlightKind::Wrap { reverse: false }, .. })
        ));

        // Confirm with ModeOk: switches view to Fahrhilfen and runs 1050 ms mosaic + 770 ms close.
        let t_confirm = t_wrapped + Duration::from_millis(250);
        assert!(m.apply(&mode_ok(), t_confirm, t));
        assert_eq!(m.view(), ClusterView::Fahrhilfen);
        let mid_change = m.frame(t_confirm + Duration::from_millis(400), scene, t);
        assert!(mid_change.iter().any(|op| matches!(op.paint, Paint::Brick { .. })));

        // After 1050 ms: steady Fahrhilfen, idle.
        let t_done = t_confirm + CHANGE_DURATION;
        assert_eq!(m.frame(t_done, scene, t), steady_cluster(ClusterView::Fahrhilfen, scene, t));
        assert_eq!(m.next_change(t_done), None);
    }

    #[test]
    fn idle_timeout_applies_highlighted_view_and_reopen_while_closing_continues_smoothly() {
        let t = timing();
        let t0 = Instant::now();
        let scene = Scene::default();
        let mut m = lit_cluster(t0);

        // Open drawer, move down to Fahrhilfen at t = 100 ms, then leave idle for 4 s.
        assert!(m.apply(&mode_notch(1), t0, t));
        let t_move = t0 + Duration::from_millis(100);
        assert!(m.apply(&mode_notch(-1), t_move, t));
        assert_eq!(m.view(), ClusterView::Navigation);

        // Just before 4 s timeout: still Navigation, drawer open.
        let _ = m.frame(t_move + Duration::from_millis(3999), scene, t);
        assert_eq!(m.view(), ClusterView::Navigation);

        // At 4 s timeout: auto-applies Fahrhilfen and begins closing + view change.
        let t_timeout = t_move + MENU_TIMEOUT;
        let _ = m.frame(t_timeout, scene, t);
        assert_eq!(m.view(), ClusterView::Fahrhilfen);
        assert!(matches!(
            m.transition,
            Some(Transition { kind: TransitionKind::Change { .. }, .. })
        ));
        assert!(matches!(m.drawer, Some(Drawer::Closing { .. })));

        // Reopen while closing at +200 ms: resumes at exact 570 ms and completes at +200 ms.
        let t_reopen = t_timeout + Duration::from_millis(200);
        assert!(m.apply(&mode_notch(1), t_reopen, t));
        match m.drawer {
            Some(Drawer::Opening { start_u, .. }) => {
                assert_eq!(start_u, Duration::from_millis(570));
            }
            other => panic!("expected Opening after reopen, got {other:?}"),
        }
        let t_reopened = t_reopen + Duration::from_millis(200);
        let _ = m.frame(t_reopened, scene, t);
        assert!(matches!(m.drawer, Some(Drawer::Open { .. })));
    }

    #[test]
    fn dark_toggles_instantly_blocks_mode_and_leaving_cluster_resets_while_keeping_view() {
        let t = timing();
        let t0 = Instant::now();
        let scene = Scene::default();
        let mut m = lit_cluster(t0);

        // Switch to Fahrhilfen first.
        m.apply(&mode_notch(1), t0, t);
        m.apply(&mode_notch(-1), t0 + Duration::from_millis(10), t);
        m.apply(&mode_ok(), t0 + Duration::from_millis(20), t);
        assert_eq!(m.view(), ClusterView::Fahrhilfen);

        // Blackout starts the 1050 ms mosaic into Dark, settles at Minimal, and ignores MODE
        // while active.
        let t_dark = t0 + Duration::from_millis(100);
        assert!(m.set_blackout(true, t_dark));
        assert!(m.is_blackout());
        assert_eq!(m.next_change(t_dark), Some(Duration::ZERO));
        let t_dark_done = t_dark + CHANGE_DURATION;
        assert_eq!(m.frame(t_dark_done, scene, t), steady_cluster(ClusterView::Minimal, scene, t));
        assert_eq!(m.next_change(t_dark_done), None);

        assert!(!m.apply(&mode_notch(1), t_dark_done + Duration::from_millis(50), t));
        assert!(m.drawer.is_none());

        // Leaving Cluster resets blackout, drawer and animations, but remembers Fahrhilfen.
        let t_off = t_dark_done + Duration::from_millis(100);
        m.observe(UpperDisplay::PreStart, t_off);
        assert!(!m.is_blackout());
        assert_eq!(m.view(), ClusterView::Fahrhilfen);
        assert_eq!(m.frame(t_off, scene, t), steady_pre_start(false));

        // MODE is ignored while not in Cluster.
        assert!(!m.apply(&mode_notch(1), t_off + Duration::from_millis(10), t));
        assert!(m.drawer.is_none());
    }

    #[test]
    fn confirming_on_open_instant_and_extreme_mode_steps_stay_well_behaved() {
        let t = timing();
        let t0 = Instant::now();
        let mut m = lit_cluster(t0);
        assert!(m.apply(&mode_notch(1), t0, t));
        // Confirming at exact u = 0 drops the drawer cleanly without a zero-progress Closing.
        assert!(m.apply(&mode_ok(), t0, t));
        assert!(m.drawer.is_none());

        assert!(m.apply(&mode_notch(1), t0 + Duration::from_millis(10), t));
        assert!(m.apply(&mode_notch(i32::MIN), t0 + Duration::from_millis(20), t));
        assert!(m.apply(&mode_notch(i32::MAX), t0 + Duration::from_millis(30), t));
    }

    #[test]
    fn theme_change_plays_mosaic_wipe_only_while_lit_and_handles_expired_transitions() {
        let t = timing();
        let t0 = Instant::now();
        let scene = Scene::default();
        let mut m = lit_cluster(t0);

        // Triggering while lit starts the 1050 ms mosaic brick wipe.
        let t1 = t0 + Duration::from_millis(100);
        m.trigger_theme_change(t1);
        assert!(matches!(m.transition, Some(Transition { kind: TransitionKind::ThemeChange, .. })));
        let mid = m.frame(t1 + Duration::from_millis(400), scene, t);
        assert!(mid.iter().any(|op| matches!(op.paint, Paint::Brick { .. })));
        assert_eq!(m.next_change(t1 + Duration::from_millis(400)), Some(Duration::ZERO));

        // After 1050 ms the wipe finishes cleanly back at steady cluster.
        let t_done = t1 + CHANGE_DURATION;
        assert_eq!(m.frame(t_done, scene, t), steady_cluster(ClusterView::Navigation, scene, t));
        assert_eq!(m.next_change(t_done), None);

        // Blackout suppresses theme-change animation (once blackout mosaic finishes).
        assert!(m.set_blackout(true, t_done));
        let t_blackout_steady = t_done + CHANGE_DURATION;
        m.trigger_theme_change(t_blackout_steady + Duration::from_millis(10));
        assert!(m.transition.is_none());

        // Leaving lit cluster suppresses theme-change animation.
        m.observe(UpperDisplay::PreStart, t_blackout_steady + Duration::from_millis(20));
        m.trigger_theme_change(t_blackout_steady + Duration::from_millis(30));
        assert!(m.transition.is_none());

        // Returning to Cluster starts Reveal; a theme change mid-Reveal does not clobber Reveal.
        let t_ign = t_blackout_steady + Duration::from_millis(40);
        m.observe(UpperDisplay::Cluster, t_ign);
        assert!(matches!(
            m.transition,
            Some(Transition { kind: TransitionKind::Reveal { .. }, .. })
        ));
        m.trigger_theme_change(t_ign + Duration::from_millis(50));
        assert!(matches!(
            m.transition,
            Some(Transition { kind: TransitionKind::Reveal { .. }, .. })
        ));

        // Once Reveal has elapsed (even before `frame()` is called), a theme change starts cleanly
        // instead of being swallowed by the stale Reveal transition (while self-test continues).
        let t_after_reveal = t_ign + REVEAL_DURATION;
        m.trigger_theme_change(t_after_reveal);
        assert!(matches!(m.transition, Some(Transition { kind: TransitionKind::ThemeChange, .. })));
    }
}
