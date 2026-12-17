//! Integer rectangles.

/// A rectangle with inclusive top-left `(x1, y1)` and exclusive bottom-right `(x2, y2)`.
///
/// The layout matches winston's `struct wlxs_rect`, so a `wlxs_region`'s rect array can be
/// viewed as `&[Rect]`. A rectangle with `x1 >= x2` or `y1 >= y2` is empty.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
}

impl Rect {
    /// The rectangle at `(x, y)` of size `width × height`.
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self { x1: x, y1: y, x2: x.saturating_add(width), y2: y.saturating_add(height) }
    }

    pub const fn width(&self) -> i32 {
        self.x2 - self.x1
    }

    pub const fn height(&self) -> i32 {
        self.y2 - self.y1
    }

    pub const fn is_empty(&self) -> bool {
        self.x1 >= self.x2 || self.y1 >= self.y2
    }

    /// Whether `other` lies completely inside `self` (an empty `other` always does).
    pub const fn contains(&self, other: &Rect) -> bool {
        other.is_empty()
            || (self.x1 <= other.x1
                && self.y1 <= other.y1
                && other.x2 <= self.x2
                && other.y2 <= self.y2)
    }

    /// The common part of both rectangles, or `None` if they don't overlap.
    pub fn intersect(&self, other: &Rect) -> Option<Rect> {
        let r = Rect {
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
            x2: self.x2.min(other.x2),
            y2: self.y2.min(other.y2),
        };
        (!r.is_empty()).then_some(r)
    }

    /// The rectangle moved by `(dx, dy)`.
    pub const fn translate(&self, dx: i32, dy: i32) -> Rect {
        Rect { x1: self.x1 + dx, y1: self.y1 + dy, x2: self.x2 + dx, y2: self.y2 + dy }
    }

    /// `self` minus `other`, as at most four disjoint non-empty rectangles: full-width bands
    /// above and below `other`, then the parts left and right of it.
    pub fn subtract(&self, other: &Rect) -> impl Iterator<Item = Rect> {
        let pieces = match self.intersect(other) {
            None => [*self, Rect::default(), Rect::default(), Rect::default()],
            Some(cut) => [
                Rect { y2: cut.y1, ..*self },
                Rect { y1: cut.y2, ..*self },
                Rect { y1: cut.y1, x2: cut.x1, y2: cut.y2, ..*self },
                Rect { x1: cut.x2, y1: cut.y1, y2: cut.y2, ..*self },
            ],
        };
        pieces.into_iter().filter(|r| !r.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn area(rects: &[Rect]) -> i32 {
        rects.iter().map(|r| r.width() * r.height()).sum()
    }

    #[test]
    fn geometry() {
        let r = Rect::new(10, 20, 30, 40);
        assert_eq!(r, Rect { x1: 10, y1: 20, x2: 40, y2: 60 });
        assert_eq!((r.width(), r.height()), (30, 40));
        assert!(!r.is_empty());
        assert!(Rect::new(0, 0, 0, 5).is_empty());
        assert!(Rect::new(0, 0, 5, -1).is_empty());
        assert_eq!(r.translate(-10, 5), Rect::new(0, 25, 30, 40));
        assert_eq!(Rect::new(i32::MAX - 1, 0, 10, 1).x2, i32::MAX);
    }

    #[test]
    fn contains() {
        let r = Rect::new(0, 0, 10, 10);
        assert!(r.contains(&Rect::new(2, 2, 8, 8)));
        assert!(r.contains(&r));
        assert!(!r.contains(&Rect::new(5, 5, 10, 10)));
        assert!(r.contains(&Rect::new(50, 50, 0, 0)));
    }

    #[test]
    fn intersect() {
        let a = Rect::new(0, 0, 10, 10);
        assert_eq!(a.intersect(&Rect::new(5, -5, 10, 10)), Some(Rect::new(5, 0, 5, 5)));
        assert_eq!(a.intersect(&Rect::new(10, 0, 5, 5)), None, "touching edges don't overlap");
        assert_eq!(a.intersect(&Rect::new(2, 2, 0, 0)), None);
    }

    #[test]
    fn subtract_hole_leaves_four_disjoint_bands() {
        let a = Rect::new(0, 0, 10, 10);
        let hole = Rect::new(3, 4, 2, 2);
        let pieces: Vec<Rect> = a.subtract(&hole).collect();
        assert_eq!(
            pieces,
            [
                Rect::new(0, 0, 10, 4),
                Rect::new(0, 6, 10, 4),
                Rect::new(0, 4, 3, 2),
                Rect::new(5, 4, 5, 2)
            ]
        );
        assert_eq!(area(&pieces), 100 - 4);
        for (i, p) in pieces.iter().enumerate() {
            assert!(p.intersect(&hole).is_none());
            assert!(pieces[i + 1..].iter().all(|q| p.intersect(q).is_none()));
        }
    }

    #[test]
    fn subtract_edge_cases() {
        let a = Rect::new(0, 0, 10, 10);
        assert_eq!(a.subtract(&Rect::new(20, 20, 5, 5)).collect::<Vec<_>>(), [a]);
        assert_eq!(a.subtract(&Rect::new(-5, -5, 20, 20)).count(), 0);
        assert_eq!(
            a.subtract(&Rect::new(0, 0, 10, 3)).collect::<Vec<_>>(),
            [Rect::new(0, 3, 10, 7)]
        );
        assert_eq!(
            a.subtract(&Rect::new(8, -1, 5, 20)).collect::<Vec<_>>(),
            [Rect::new(0, 0, 8, 10)]
        );
    }
}
