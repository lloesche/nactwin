//! Dual-slot `"Personal"` view composition for the 12-inch instrument cluster.
//!
//! Splits the `800 × 480` configurable right pane into two equal slots whose width matches the
//! `Window`-mode LVDS2 map calibration (`WINDOW_WIDTH_PX / FULL_WIDTH_PX = 1/2`), maps each
//! configured widget to LVDS2, guidance or a layered drawing over the shared backdrop.

use eframe::egui::{Rect, pos2};
use nac_cluster::PersonalWidget;
use nac_vuc::can::ClusterDisplayMode;

use super::compose::{Op, Paint, Scene, push_clipped};
use crate::dashboard::art::PERSONAL_BACKGROUND;

/// Only a widget pair and the availability of its video frame survive a selection change.
#[derive(Clone, Copy, Debug)]
pub(super) struct Selection {
    pub widgets: [PersonalWidget; 2],
    pub feed: Option<ClusterDisplayMode>,
}

/// Compile-time invariant locking the two equal `"Personal"` slots, and
/// the coded `Window`-mode LVDS2 map width (`slot width == WINDOW_WIDTH_PX == pane / 2`).
const _: () = {
    assert!(
        ClusterDisplayMode::WINDOW_WIDTH_PX as usize * 2
            == ClusterDisplayMode::FULL_WIDTH_PX as usize
    );
};

/// Horizontal fraction of `pane` occupied by one `"Personal"` slot (`WINDOW_WIDTH_PX /
/// FULL_WIDTH_PX`), resolved at compile time from [`ClusterDisplayMode::Window`].
const SLOT_WIDTH_FRAC: f32 = match ClusterDisplayMode::Window.video_width_fraction() {
    Some(frac) => frac,
    None => panic!("Window mode must define a video width fraction"),
};

/// Splits `pane` into the `[Left, Right]` slots whose width equals the `Window` LVDS2 map width
/// (`pane.width() * SLOT_WIDTH_FRAC`).
pub(super) fn slot_rects(pane: Rect) -> [Rect; 2] {
    let split_x = pane.min.x + pane.width() * SLOT_WIDTH_FRAC;
    [
        Rect::from_min_max(pane.min, pos2(split_x, pane.max.y)),
        Rect::from_min_max(pos2(split_x, pane.min.y), pane.max),
    ]
}

/// Appends the display-list ops for both `"Personal"` slots inside `pane`.
pub(super) fn push_content(
    scene: Scene,
    tex_alpha: f32,
    road_alpha: f32,
    pane: Rect,
    ops: &mut Vec<Op>,
) {
    push_clipped(ops, Paint::Group(&PERSONAL_BACKGROUND), tex_alpha, pane);
    for (widget, rect) in scene.personal.into_iter().zip(slot_rects(pane)) {
        push_widget(widget, scene, tex_alpha, road_alpha, rect, ops);
    }
    push_clipped(ops, Paint::Layer("personal-divider"), tex_alpha, pane);
}

/// The OK acknowledgement changes only the affected slots. The backdrop and divider stay steady.
pub(super) fn dissolve(from: Scene, to: Scene, progress: f32, pane: Rect, ops: &mut Vec<Op>) {
    push_clipped(ops, Paint::Group(&PERSONAL_BACKGROUND), 1.0, pane);
    for (i, rect) in slot_rects(pane).into_iter().enumerate() {
        let opacity = if from.personal[i] == to.personal[i] {
            1.0
        } else {
            push_widget(from.personal[i], from, 1.0 - progress, 1.0 - progress, rect, ops);
            progress
        };
        push_widget(to.personal[i], to, opacity, opacity, rect, ops);
    }
    push_clipped(ops, Paint::Layer("personal-divider"), 1.0, pane);
}

fn push_widget(
    widget: PersonalWidget,
    scene: Scene,
    alpha: f32,
    road: f32,
    rect: Rect,
    ops: &mut Vec<Op>,
) {
    let (paint, opacity) = match widget {
        PersonalWidget::Navigation if scene.feed == Some(ClusterDisplayMode::Window) => {
            (Paint::Feed { rect }, road)
        }
        PersonalWidget::Navigation if scene.guidance => (Paint::Guidance { rect }, road),
        PersonalWidget::Navigation | PersonalWidget::Blank => return,
        _ => (Paint::PersonalWidget { widget, rect }, alpha),
    };
    push_clipped(ops, paint, opacity, rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::art::artwork;
    use crate::dashboard::motion::compose::{ClusterView, steady_cluster, view_change_frame};

    #[test]
    fn slot_rects_partition_pane_cleanly_at_window_width() {
        let pane = artwork().motion_timing.pane;
        let [left, right] = slot_rects(pane);
        assert_eq!(left.min, pane.min);
        assert_eq!(right.max, pane.max);
        assert_eq!(left.max.x, right.min.x);
        assert_eq!(
            left.width(),
            pane.width() * ClusterDisplayMode::Window.video_width_fraction().unwrap()
        );
    }

    #[test]
    fn personal_view_clips_window_feed_guidance_and_driving_aids_to_their_slots() {
        let t = &artwork().motion_timing;
        let [left_rect, right_rect] = slot_rects(t.pane);

        let nav_rpm = steady_cluster(
            ClusterView::Personal,
            Scene { feed: Some(ClusterDisplayMode::Window), ..Scene::default() },
            t,
        );
        assert!(nav_rpm.contains(&Op::clipped(Paint::Feed { rect: left_rect }, 1.0, left_rect)));
        assert!(nav_rpm.contains(&Op::clipped(
            Paint::PersonalWidget { widget: PersonalWidget::Rpm, rect: right_rect },
            1.0,
            right_rect,
        )));

        // Cross-mode safety: a Window texture arriving mid-transition from Navigation -> Personal
        // paints only in incoming Personal (left_rect), never stretched into outgoing Navigation.
        let nav_to_personal = view_change_frame(
            ClusterView::Navigation,
            ClusterView::Personal,
            310.0,
            Scene { feed: Some(ClusterDisplayMode::Window), ..Scene::default() },
            t,
        );
        assert!(!nav_to_personal.iter().any(|op| op.paint == Paint::Feed { rect: t.pane }));
        // Likewise, a FullScreen texture arriving mid-transition Personal -> Navigation is never
        // cropped into outgoing Personal's left_rect.
        let personal_to_nav = view_change_frame(
            ClusterView::Personal,
            ClusterView::Navigation,
            310.0,
            Scene { feed: Some(ClusterDisplayMode::FullScreen), ..Scene::default() },
            t,
        );
        assert!(!personal_to_nav.iter().any(|op| op.paint == Paint::Feed { rect: left_rect }));

        let aids_guidance = steady_cluster(
            ClusterView::Personal,
            Scene {
                guidance: true,
                personal: [PersonalWidget::DrivingAids, PersonalWidget::Navigation],
                ..Scene::default()
            },
            t,
        );
        assert!(aids_guidance.contains(&Op::clipped(
            Paint::PersonalWidget { widget: PersonalWidget::DrivingAids, rect: left_rect },
            1.0,
            left_rect,
        )));
        assert!(aids_guidance.contains(&Op::clipped(
            Paint::Guidance { rect: right_rect },
            1.0,
            right_rect,
        )));
    }
}
