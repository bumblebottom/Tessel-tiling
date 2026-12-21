//! Plain geometry, independent of CoreGraphics so the core logic is testable anywhere.
//! Coordinates are the window server's: origin at the top-left of the main display,
//! y grows downwards.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

pub const fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect { x, y, w, h }
}

impl Rect {
    pub fn max_x(&self) -> f64 {
        self.x + self.w
    }
    pub fn max_y(&self) -> f64 {
        self.y + self.h
    }
    pub fn center(&self) -> Point {
        Point {
            x: self.x + self.w / 2.0,
            y: self.y + self.h / 2.0,
        }
    }
    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x && p.x < self.max_x() && p.y >= self.y && p.y < self.max_y()
    }
    /// Area shared with `o` (0 when they don't overlap).
    pub fn overlap_area(&self, o: &Rect) -> f64 {
        let w = self.max_x().min(o.max_x()) - self.x.max(o.x);
        let h = self.max_y().min(o.max_y()) - self.y.max(o.y);
        if w > 0.0 && h > 0.0 {
            w * h
        } else {
            0.0
        }
    }
    /// All four values within `tol` of each other.
    pub fn close(&self, o: &Rect, tol: f64) -> bool {
        (self.x - o.x).abs() <= tol
            && (self.y - o.y).abs() <= tol
            && (self.w - o.w).abs() <= tol
            && (self.h - o.h).abs() <= tol
    }
    pub fn same_origin(&self, o: &Rect, tol: f64) -> bool {
        (self.x - o.x).abs() <= tol && (self.y - o.y).abs() <= tol
    }
    pub fn same_size(&self, o: &Rect, tol: f64) -> bool {
        (self.w - o.w).abs() <= tol && (self.h - o.h).abs() <= tol
    }
    /// Shrink by insets (top, bottom, left, right); never below zero size.
    pub fn inset(&self, t: f64, b: f64, l: f64, r: f64) -> Rect {
        rect(
            self.x + l,
            self.y + t,
            (self.w - l - r).max(0.0),
            (self.h - t - b).max(0.0),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dir {
    West,
    East,
    North,
    South,
}

impl Dir {
    pub fn parse(s: &str) -> Option<Dir> {
        match s {
            "west" | "left" | "h" => Some(Dir::West),
            "east" | "right" | "r" | "l" => Some(Dir::East),
            "north" | "up" | "u" | "k" => Some(Dir::North),
            "south" | "down" | "d" | "j" => Some(Dir::South),
            _ => None,
        }
    }
    pub fn opposite(self) -> Dir {
        match self {
            Dir::West => Dir::East,
            Dir::East => Dir::West,
            Dir::North => Dir::South,
            Dir::South => Dir::North,
        }
    }
}

/// Pick the rect nearest to `from` in direction `dir` (geometric, like Hyprland's
/// movefocus). Candidates overlapping `from` on the perpendicular axis win over
/// diagonal ones; then the nearest edge; then the best-aligned centre.
pub fn neighbor<T: Copy>(from: Rect, dir: Dir, rects: &[(T, Rect)]) -> Option<T> {
    let fc = from.center();
    let mut best: Option<(f64, T)> = None;
    for &(id, r) in rects {
        let c = r.center();
        let (ahead, dist, overlap) = match dir {
            Dir::West => (
                c.x < fc.x && r.x < from.x - 1.0,
                from.x - r.max_x(),
                from.max_y().min(r.max_y()) - from.y.max(r.y),
            ),
            Dir::East => (
                c.x > fc.x && r.max_x() > from.max_x() + 1.0,
                r.x - from.max_x(),
                from.max_y().min(r.max_y()) - from.y.max(r.y),
            ),
            Dir::North => (
                c.y < fc.y && r.y < from.y - 1.0,
                from.y - r.max_y(),
                from.max_x().min(r.max_x()) - from.x.max(r.x),
            ),
            Dir::South => (
                c.y > fc.y && r.max_y() > from.max_y() + 1.0,
                r.y - from.max_y(),
                from.max_x().min(r.max_x()) - from.x.max(r.x),
            ),
        };
        if !ahead {
            continue;
        }
        let perp = match dir {
            Dir::West | Dir::East => (c.y - fc.y).abs(),
            Dir::North | Dir::South => (c.x - fc.x).abs(),
        };
        let score = if overlap > 0.0 { 0.0 } else { 1e7 } + dist.max(0.0) * 10.0 + perp * 0.01;
        if best.as_ref().is_none_or(|(s, _)| score < *s) {
            best = Some((score, id));
        }
    }
    best.map(|(_, id)| id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbor_prefers_overlapping() {
        let from = rect(0.0, 0.0, 100.0, 100.0);
        let rs = [
            (1, rect(110.0, 0.0, 100.0, 50.0)),
            (2, rect(110.0, 60.0, 100.0, 40.0)),
            (3, rect(0.0, 110.0, 100.0, 50.0)),
        ];
        assert_eq!(neighbor(from, Dir::East, &rs), Some(1));
        assert_eq!(neighbor(from, Dir::South, &rs), Some(3));
        assert_eq!(neighbor(from, Dir::West, &rs), None);
        assert_eq!(neighbor(from, Dir::North, &rs), None);
    }

    #[test]
    fn dir_parse() {
        assert_eq!(Dir::parse("west"), Some(Dir::West));
        assert_eq!(Dir::parse("left"), Some(Dir::West));
        assert_eq!(Dir::parse("h"), Some(Dir::West));
        assert_eq!(Dir::parse("east"), Some(Dir::East));
        assert_eq!(Dir::parse("right"), Some(Dir::East));
        assert_eq!(Dir::parse("r"), Some(Dir::East));
        assert_eq!(Dir::parse("l"), Some(Dir::East));
        assert_eq!(Dir::parse("north"), Some(Dir::North));
        assert_eq!(Dir::parse("up"), Some(Dir::North));
        assert_eq!(Dir::parse("u"), Some(Dir::North));
        assert_eq!(Dir::parse("k"), Some(Dir::North));
        assert_eq!(Dir::parse("south"), Some(Dir::South));
        assert_eq!(Dir::parse("down"), Some(Dir::South));
        assert_eq!(Dir::parse("d"), Some(Dir::South));
        assert_eq!(Dir::parse("j"), Some(Dir::South));
        assert_eq!(Dir::parse("nope"), None);
    }

    #[test]
    fn overlap_and_inset() {
        let a = rect(0.0, 0.0, 10.0, 10.0);
        assert_eq!(a.overlap_area(&rect(5.0, 5.0, 10.0, 10.0)), 25.0);
        assert_eq!(a.overlap_area(&rect(10.0, 0.0, 10.0, 10.0)), 0.0);
        assert_eq!(a.inset(1.0, 2.0, 3.0, 4.0), rect(3.0, 1.0, 3.0, 7.0));
        assert_eq!(a.inset(20.0, 20.0, 20.0, 20.0).w, 0.0);
    }
}
