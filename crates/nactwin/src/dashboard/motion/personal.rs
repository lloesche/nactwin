//! Dual-slot `"Personal"` view composition for the 12-inch instrument cluster.
//!
//! Splits the `800 × 480` configurable right pane into two equal slots whose width matches the
//! `Window`-mode LVDS2 map calibration (`WINDOW_WIDTH_PX / FULL_WIDTH_PX = 1/2`), maps each
//! configured [`PersonalWidget`] to either LVDS2 video, CAN guidance, translated driving-aids
//! artwork, or a pure-vector [`PersonalTile`], and emits display-list [`Op`] entries clipped to
//! each slot.

use eframe::egui::{Rect, pos2, vec2};
use nac_cluster::PersonalWidget;
use nac_vuc::can::ClusterDisplayMode;

use super::compose::{ASSIST_GROUP, Op, Paint, Scene, push_clipped};
use super::timing::MOSAIC_COLS;

/// Compile-time invariant locking the two equal `"Personal"` slots, the mosaic column grid, and
/// the coded `Window`-mode LVDS2 map width (`slot width == WINDOW_WIDTH_PX == pane / 2`).
const _: () = {
    assert!(
        ClusterDisplayMode::WINDOW_WIDTH_PX as usize * 2
            == ClusterDisplayMode::FULL_WIDTH_PX as usize
    );
    assert!(MOSAIC_COLS.is_multiple_of(2));
};

/// Horizontal fraction of `pane` occupied by one `"Personal"` slot (`WINDOW_WIDTH_PX /
/// FULL_WIDTH_PX`), resolved at compile time from [`ClusterDisplayMode::Window`].
const SLOT_WIDTH_FRAC: f32 = match ClusterDisplayMode::Window.video_width_fraction() {
    Some(frac) => frac,
    None => panic!("Window mode must define a video width fraction"),
};

/// Number of mosaic columns spanned by one `"Personal"` slot (`WINDOW_WIDTH_PX / FULL_WIDTH_PX`
/// of [`MOSAIC_COLS`]).
pub const SLOT_COLS: usize = MOSAIC_COLS * ClusterDisplayMode::WINDOW_WIDTH_PX as usize
    / ClusterDisplayMode::FULL_WIDTH_PX as usize;

/// Pure-vector `"Personal"` half-pane slot (`Left` = columns `0..SLOT_COLS`, `Right` =
/// `SLOT_COLS..MOSAIC_COLS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PersonalSlot {
    Left = 0,
    Right = 1,
}

/// Pure-vector tile content drawn inside one `"Personal"` half-pane slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PersonalTile {
    Blank,
    Rpm,
    TripComputer,
    EngineTemp,
}

/// Splits `pane` into the `[Left, Right]` slots whose width equals the `Window` LVDS2 map width
/// (`pane.width() * SLOT_WIDTH_FRAC`).
fn slot_rects(pane: Rect) -> [(PersonalSlot, Rect); 2] {
    let split_x = pane.min.x + pane.width() * SLOT_WIDTH_FRAC;
    [
        (PersonalSlot::Left, Rect::from_min_max(pane.min, pos2(split_x, pane.max.y))),
        (PersonalSlot::Right, Rect::from_min_max(pos2(split_x, pane.min.y), pane.max)),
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
    for (widget, (slot, rect)) in scene.personal.into_iter().zip(slot_rects(pane)) {
        let tile = match widget {
            PersonalWidget::Navigation if scene.feed == Some(ClusterDisplayMode::Window) => {
                push_clipped(ops, Paint::Feed { rect }, road_alpha, rect);
                continue;
            }
            PersonalWidget::Navigation if scene.guidance => {
                push_clipped(ops, Paint::Guidance { rect }, road_alpha, rect);
                continue;
            }
            PersonalWidget::DrivingAids => {
                let offset = vec2(rect.center().x - pane.center().x, 0.0);
                for (id, alpha) in [(ASSIST_GROUP[0], tex_alpha), (ASSIST_GROUP[1], road_alpha)] {
                    push_clipped(ops, Paint::TranslatedLayer { id, offset }, alpha, rect);
                }
                continue;
            }
            PersonalWidget::Navigation | PersonalWidget::Blank => PersonalTile::Blank,
            PersonalWidget::Rpm => PersonalTile::Rpm,
            PersonalWidget::TripComputer => PersonalTile::TripComputer,
            PersonalWidget::EngineTemp => PersonalTile::EngineTemp,
        };
        push_clipped(ops, Paint::PersonalWidget { tile, slot, rect }, tex_alpha, rect);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::art::artwork;
    use crate::dashboard::motion::compose::{ClusterView, steady_cluster, view_change_frame};

    #[test]
    fn slot_rects_partition_pane_cleanly_at_window_width() {
        let pane = artwork().motion_timing.pane;
        let [(ls, left), (rs, right)] = slot_rects(pane);
        assert_eq!((ls, rs), (PersonalSlot::Left, PersonalSlot::Right));
        assert_eq!(left.min, pane.min);
        assert_eq!(right.max, pane.max);
        assert_eq!(left.max.x, right.min.x);
        assert_eq!(
            left.width(),
            pane.width() * ClusterDisplayMode::Window.video_width_fraction().unwrap()
        );
        assert_eq!(SLOT_COLS * 2, MOSAIC_COLS);
    }

    #[test]
    fn personal_view_composes_window_feed_guidance_and_translated_driving_aids_in_half_panes() {
        let t = &artwork().motion_timing;
        let [(_, left_rect), (_, right_rect)] = slot_rects(t.pane);

        let nav_rpm = steady_cluster(
            ClusterView::Personal,
            Scene { feed: Some(ClusterDisplayMode::Window), ..Scene::default() },
            t,
        );
        assert!(nav_rpm.contains(&Op::clipped(Paint::Feed { rect: left_rect }, 1.0, left_rect)));
        assert!(nav_rpm.contains(&Op::clipped(
            Paint::PersonalWidget {
                tile: PersonalTile::Rpm,
                slot: PersonalSlot::Right,
                rect: right_rect,
            },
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
        let dx = left_rect.center().x - t.pane.center().x;
        assert!(aids_guidance.contains(&Op::clipped(
            Paint::TranslatedLayer { id: ASSIST_GROUP[1], offset: vec2(dx, 0.0) },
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
