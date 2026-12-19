//! Sets of disjoint rectangles.

use alloc::vec::Vec;

use crate::Rect;

/// An area made of disjoint, non-empty rectangles.
///
/// Disjointness matters for compositing: blending a pixel twice would darken it. Every
/// operation keeps it, given that the rect slices passed in are disjoint themselves (winston's
/// regions are).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Region {
    rects: Vec<Rect>,
}

impl Region {
    pub const fn new() -> Self {
        Self { rects: Vec::new() }
    }

    pub fn rects(&self) -> &[Rect] {
        &self.rects
    }

    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    pub fn clear(&mut self) {
        self.rects.clear();
    }

    /// Adds `rect` to the area. Rectangles it covers completely are absorbed, so damaging a
    /// whole output always collapses to a single rect.
    pub fn union_rect(&mut self, rect: Rect) {
        if rect.is_empty() {
            return;
        }
        self.rects.retain(|r| !rect.contains(r));
        let mut pieces = Vec::from([rect]);
        for existing in &self.rects {
            pieces = pieces.iter().flat_map(|p| p.subtract(existing)).collect();
        }
        self.rects.extend(pieces);
    }

    /// The part of the area inside `rect`.
    pub fn intersect_rect(&self, rect: &Rect) -> Region {
        Region { rects: self.rects.iter().filter_map(|r| r.intersect(rect)).collect() }
    }

    /// The part of the area inside the disjoint rects `other`.
    pub fn intersect(&self, other: &[Rect]) -> Region {
        let rects = self.rects.iter().flat_map(|r| other.iter().filter_map(|o| r.intersect(o)));
        Region { rects: rects.collect() }
    }

    /// The part of the area outside the rects `other`.
    pub fn subtract(&self, other: &[Rect]) -> Region {
        let mut rects = self.rects.clone();
        for cut in other {
            rects = rects.iter().flat_map(|r| r.subtract(cut)).collect();
        }
        Region { rects }
    }
}

impl From<Rect> for Region {
    fn from(rect: Rect) -> Self {
        let mut region = Region::new();
        region.union_rect(rect);
        region
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checks the invariant and returns the covered area.
    fn area(region: &Region) -> i32 {
        let rects = region.rects();
        for (i, r) in rects.iter().enumerate() {
            assert!(!r.is_empty(), "empty rect in {region:?}");
            assert!(
                rects[i + 1..].iter().all(|q| r.intersect(q).is_none()),
                "overlap in {region:?}"
            );
        }
        rects.iter().map(|r| r.width() * r.height()).sum()
    }

    fn covers(region: &Region, x: i32, y: i32) -> bool {
        region.rects().iter().any(|r| r.contains(&Rect::new(x, y, 1, 1)))
    }

    #[test]
    fn union_of_overlapping_rects_stays_disjoint() {
        let mut region = Region::new();
        region.union_rect(Rect::new(0, 0, 10, 10));
        region.union_rect(Rect::new(5, 5, 10, 10));
        region.union_rect(Rect::new(2, 2, 2, 2));
        region.union_rect(Rect::new(0, 0, 0, 10));
        assert_eq!(area(&region), 100 + 100 - 25);
        assert!(covers(&region, 14, 14) && covers(&region, 0, 9) && !covers(&region, 14, 0));
    }

    #[test]
    fn shared_viewports_extend_the_visible_area_only_where_needed() {
        let visible = Rect::new(0, 100, 1600, 480);
        let mut region = Region::from(visible);
        region.union_rect(Rect::new(0, 100, 800, 480));
        assert_eq!(region.rects(), [visible]);
        region.union_rect(Rect::new(800, 0, 800, 480));
        assert_eq!(area(&region), 1600 * 480 + 800 * 100);
        assert!(covers(&region, 800, 0) && covers(&region, 1599, 579));
        assert!(!covers(&region, 799, 99));
    }

    #[test]
    fn union_absorbs_covered_rects() {
        let mut region = Region::new();
        for i in 0..8 {
            region.union_rect(Rect::new(i * 10, i * 5, 7, 3));
        }
        region.union_rect(Rect::new(0, 0, 800, 480));
        assert_eq!(region.rects(), [Rect::new(0, 0, 800, 480)]);
        assert!(!region.is_empty());
        region.clear();
        assert!(region.is_empty());
    }

    #[test]
    fn intersect() {
        let mut region = Region::from(Rect::new(0, 0, 10, 10));
        region.union_rect(Rect::new(20, 0, 10, 10));
        let clipped = region.intersect_rect(&Rect::new(5, 5, 20, 20));
        assert_eq!(clipped.rects(), [Rect::new(5, 5, 5, 5), Rect::new(20, 5, 5, 5)]);
        let other = [Rect::new(0, 0, 3, 3), Rect::new(25, 0, 100, 1), Rect::new(40, 40, 1, 1)];
        assert_eq!(
            region.intersect(&other).rects(),
            [Rect::new(0, 0, 3, 3), Rect::new(25, 0, 5, 1)]
        );
        assert!(region.intersect(&[]).is_empty());
    }

    #[test]
    fn subtract() {
        let region = Region::from(Rect::new(0, 0, 10, 10));
        let holes = [Rect::new(2, 2, 2, 2), Rect::new(6, 6, 10, 10)];
        let rest = region.subtract(&holes);
        assert_eq!(area(&rest), 100 - 4 - 16);
        assert!(!covers(&rest, 3, 3) && !covers(&rest, 7, 7) && covers(&rest, 5, 5));
        assert_eq!(region.subtract(&[Rect::new(-1, -1, 12, 12)]), Region::new());
        assert_eq!(region.subtract(&[]), region);
    }

    #[test]
    fn empty_rects_are_ignored() {
        assert!(Region::from(Rect::new(3, 3, 0, 0)).is_empty());
    }
}
