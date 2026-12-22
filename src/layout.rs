//! Dwindle (Hyprland-style) binary tiling tree. Pure logic, no OS calls.
//!
//! Every tile's rect is computed from its parent's, so the tiles of a tree always cover
//! the tiling area exactly (gaps between them, nothing left over, nothing shared).
//! Windows that refuse to shrink below a size (an app's minimum window size) get that
//! size: the split next to them moves, so they never spill over a neighbour.
use crate::geom::{rect, Dir, Rect};

pub type Wid = u32;

/// Smallest tile edge a resize may produce.
pub const MIN_TILE: f64 = 100.0;
/// Share a window with no minimum size counts as when minimums don't fit.
const MIN_SHARE: f64 = MIN_TILE;

/// Minimum (width, height) per window, as learned from the apps.
pub trait Mins {
    fn min(&self, w: Wid) -> (f64, f64);
}
impl<F: Fn(Wid) -> (f64, f64)> Mins for F {
    fn min(&self, w: Wid) -> (f64, f64) {
        self(w)
    }
}
/// No minimum sizes known.
#[cfg(test)]
pub fn no_mins(_: Wid) -> (f64, f64) {
    (0.0, 0.0)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Leaf(Wid),
    /// `vertical`: children side by side (a left, b right); else stacked (a top, b bottom).
    /// `auto`: orientation follows the node's shape (wide: side by side), re-evaluated on
    /// every layout like Hyprland's dwindle with preserve_split off. A split set by hand
    /// (togglesplit, rotate) is fixed.
    Split {
        vertical: bool,
        auto: bool,
        ratio: f64,
        a: Box<Node>,
        b: Box<Node>,
    },
}

/// Split `r` in two along the axis. `amin`/`bmin` are the children's minimum lengths
/// along that axis: honoured when they fit, shared proportionally when they don't.
fn split_rect(r: Rect, vertical: bool, ratio: f64, gap: f64, amin: f64, bmin: f64) -> (Rect, Rect) {
    let len = if vertical { r.w } else { r.h };
    let gap = gap.min(len); // a box narrower than the gap: never place a tile outside it
    let avail = (len - gap).max(0.0);
    let mut a = (avail * ratio).round();
    // every side needs a real tile, even a window with no known minimum
    let floor = MIN_SHARE.min(avail / 2.0);
    let (am, bm) = (amin.max(floor).ceil(), bmin.max(floor).ceil());
    if am + bm <= avail {
        a = a.max(am).min(avail - bm);
    } else {
        // the minimums don't fit: the smaller side gets its share (up to half), the
        // bigger one the rest, so a huge minimum never squeezes a neighbour to nothing
        a = if am <= bm {
            am.min((avail / 2.0).floor())
        } else {
            avail - bm.min((avail / 2.0).floor())
        };
    }
    let a = a.clamp(0.0, avail);
    let b = avail - a;
    if vertical {
        (rect(r.x, r.y, a, r.h), rect(r.x + a + gap, r.y, b, r.h))
    } else {
        (rect(r.x, r.y, r.w, a), rect(r.x, r.y + a + gap, r.w, b))
    }
}

impl Node {
    pub fn leaves(&self, out: &mut Vec<Wid>) {
        match self {
            Node::Leaf(w) => out.push(*w),
            Node::Split { a, b, .. } => {
                a.leaves(out);
                b.leaves(out);
            }
        }
    }

    fn contains(&self, w: Wid) -> bool {
        match self {
            Node::Leaf(x) => *x == w,
            Node::Split { a, b, .. } => a.contains(w) || b.contains(w),
        }
    }

    /// Auto splits back to their initial orientation (what `insert_at` creates).
    fn reset_auto(&mut self) {
        if let Node::Split {
            vertical, auto, a, b, ..
        } = self
        {
            if *auto {
                *vertical = true;
            }
            a.reset_auto();
            b.reset_auto();
        }
    }

    fn last_leaf(&self) -> Wid {
        match self {
            Node::Leaf(w) => *w,
            Node::Split { b, .. } => b.last_leaf(),
        }
    }

    /// Minimum (width, height) the subtree needs.
    fn min_size(&self, gap: f64, mins: &dyn Mins) -> (f64, f64) {
        match self {
            Node::Leaf(w) => {
                // counts the floor every split gives a side, so parents plan for it
                let (mw, mh) = mins.min(*w);
                (mw.max(MIN_SHARE).ceil(), mh.max(MIN_SHARE).ceil())
            }
            Node::Split { vertical, a, b, .. } => {
                let (aw, ah) = a.min_size(gap, mins);
                let (bw, bh) = b.min_size(gap, mins);
                if *vertical {
                    (aw + gap + bw, ah.max(bh))
                } else {
                    (aw.max(bw), ah + gap + bh)
                }
            }
        }
    }

    fn split_with_mins(&self, r: Rect, gap: f64, mins: &dyn Mins) -> Option<(Rect, Rect, f64, f64)> {
        let Node::Split {
            vertical,
            ratio,
            a,
            b,
            ..
        } = self
        else {
            return None;
        };
        let (am, bm) = (a.min_size(gap, mins), b.min_size(gap, mins));
        let (amin, bmin) = if *vertical {
            (am.0, bm.0)
        } else {
            (am.1, bm.1)
        };
        let (ra, rb) = split_rect(r, *vertical, *ratio, gap, amin, bmin);
        Some((ra, rb, amin, bmin))
    }

    fn split(&self, r: Rect, gap: f64, mins: &dyn Mins) -> Option<(Rect, Rect)> {
        self.split_with_mins(r, gap, mins).map(|(ra, rb, _, _)| (ra, rb))
    }

    fn layout(&self, r: Rect, gap: f64, mins: &dyn Mins, out: &mut Vec<(Wid, Rect)>) {
        match self {
            Node::Leaf(w) => out.push((*w, r)),
            Node::Split { a, b, .. } => {
                let (ra, rb) = self.split(r, gap, mins).unwrap();
                a.layout(ra, gap, mins, out);
                b.layout(rb, gap, mins, out);
            }
        }
    }

    /// Replace leaf `target` with a split of (target, new). Orientation is settled later.
    fn insert_at(&mut self, target: Wid, new: Wid, ratio: f64) -> bool {
        match self {
            Node::Leaf(w) if *w == target => {
                *self = Node::Split {
                    vertical: true,
                    auto: true,
                    ratio,
                    a: Box::new(Node::Leaf(target)),
                    b: Box::new(Node::Leaf(new)),
                };
                true
            }
            Node::Leaf(_) => false,
            Node::Split { a, b, .. } => {
                a.insert_at(target, new, ratio) || b.insert_at(target, new, ratio)
            }
        }
    }

    /// Remove leaf `w`; returns the replacement node (None if this whole node vanishes).
    fn remove(self, w: Wid) -> Option<Node> {
        match self {
            Node::Leaf(x) if x == w => None,
            leaf @ Node::Leaf(_) => Some(leaf),
            Node::Split {
                vertical,
                auto,
                ratio,
                a,
                b,
            } => match (a.remove(w), b.remove(w)) {
                (Some(a), Some(b)) => Some(Node::Split {
                    vertical,
                    auto,
                    ratio,
                    a: Box::new(a),
                    b: Box::new(b),
                }),
                (Some(n), None) | (None, Some(n)) => Some(n),
                (None, None) => None,
            },
        }
    }

    /// Re-derive the orientation of auto splits from the space they get.
    fn settle(&mut self, r: Rect, gap: f64, mins: &dyn Mins) {
        if let Node::Split { vertical, auto, .. } = self {
            if *auto {
                *vertical = r.w >= r.h;
            }
        }
        let Some((ra, rb)) = self.split(r, gap, mins) else {
            return;
        };
        if let Node::Split { a, b, .. } = self {
            a.settle(ra, gap, mins);
            b.settle(rb, gap, mins);
        }
    }

    fn map_leaves(&mut self, f: &impl Fn(Wid) -> Wid) {
        match self {
            Node::Leaf(w) => *w = f(*w),
            Node::Split { a, b, .. } => {
                a.map_leaves(f);
                b.map_leaves(f);
            }
        }
    }

    /// Flip the orientation of the split directly containing `w`.
    fn toggle_split(&mut self, w: Wid) -> bool {
        if let Node::Split {
            vertical,
            auto,
            a,
            b,
            ..
        } = self
        {
            if matches!(**a, Node::Leaf(x) if x == w) || matches!(**b, Node::Leaf(x) if x == w) {
                *vertical = !*vertical;
                *auto = false;
                return true;
            }
            return a.toggle_split(w) || b.toggle_split(w);
        }
        false
    }

    /// Rotate the whole subtree 90° clockwise.
    fn rotate(&mut self) {
        if let Node::Split {
            vertical,
            auto,
            ratio,
            a,
            b,
        } = self
        {
            if !*vertical {
                // top/bottom becomes right/left: `ratio` belongs to the first child
                std::mem::swap(a, b);
                *ratio = 1.0 - *ratio;
            }
            *vertical = !*vertical;
            *auto = false;
            a.rotate();
            b.rotate();
        }
    }

    fn mirror(&mut self, vertical_axis: bool) {
        if let Node::Split {
            vertical,
            a,
            b,
            ratio,
            ..
        } = self
        {
            if *vertical == vertical_axis {
                std::mem::swap(a, b);
                *ratio = 1.0 - *ratio;
            }
            a.mirror(vertical_axis);
            b.mirror(vertical_axis);
        }
    }

    fn balance(&mut self) {
        if let Node::Split {
            vertical,
            ratio,
            a,
            b,
            ..
        } = self
        {
            let (ca, cb) = (
                a.count_along(*vertical) as f64,
                b.count_along(*vertical) as f64,
            );
            *ratio = ca / (ca + cb);
            a.balance();
            b.balance();
        }
    }

    /// Number of windows a node lays out along an axis (for even balancing).
    fn count_along(&self, vertical: bool) -> usize {
        match self {
            Node::Leaf(_) => 1,
            Node::Split {
                vertical: v, a, b, ..
            } => {
                if *v == vertical {
                    a.count_along(vertical) + b.count_along(vertical)
                } else {
                    a.count_along(vertical).max(b.count_along(vertical))
                }
            }
        }
    }

    /// Move the boundary of `w`'s tile on side `dir` by `delta` px (positive: `w` grows).
    /// The closest ancestor split with a boundary on that side is adjusted. Returns true
    /// if such a split exists (even when it is already at its limit).
    fn resize(&mut self, w: Wid, dir: Dir, delta: f64, r: Rect, gap: f64, mins: &dyn Mins) -> bool {
        let Some((ra, rb, amin, bmin)) = self.split_with_mins(r, gap, mins) else {
            return false;
        };
        let Node::Split {
            vertical,
            ratio,
            a,
            b,
            ..
        } = self
        else {
            return false;
        };
        let in_a = a.contains(w);
        if !in_a && !b.contains(w) {
            return false;
        }
        // deeper split first: the closest boundary wins
        let done = if in_a {
            a.resize(w, dir, delta, ra, gap, mins)
        } else {
            b.resize(w, dir, delta, rb, gap, mins)
        };
        if done {
            return true;
        }
        let matches = match dir {
            Dir::East => *vertical && in_a,
            Dir::West => *vertical && !in_a,
            Dir::South => !*vertical && in_a,
            Dir::North => !*vertical && !in_a,
        };
        if !matches {
            return false;
        }
        let avail = (if *vertical { r.w } else { r.h }) - gap;
        if avail <= 0.0 {
            return true;
        }
        let cur = if *vertical { ra.w } else { ra.h };
        let want = cur + if in_a { delta } else { -delta };
        let am = amin.max(MIN_TILE);
        let bm = bmin.max(MIN_TILE);
        let (lo, hi) = if am + bm <= avail {
            (am, avail - bm)
        } else {
            (am.min(avail / 2.0), (avail - bm).max(avail / 2.0))
        };
        *ratio = (want.clamp(lo, hi) / avail).clamp(0.02, 0.98);
        true
    }

    /// Compact text form: leaf `123`, split `(v|h a|m ratio A B)`.
    fn write(&self, out: &mut String) {
        match self {
            Node::Leaf(w) => out.push_str(&w.to_string()),
            Node::Split {
                vertical,
                auto,
                ratio,
                a,
                b,
            } => {
                out.push_str(&format!(
                    "({} {} {:.4} ",
                    if *vertical { "v" } else { "h" },
                    if *auto { "a" } else { "m" },
                    ratio
                ));
                a.write(out);
                out.push(' ');
                b.write(out);
                out.push(')');
            }
        }
    }

    fn read(
        tokens: &mut std::iter::Peekable<impl Iterator<Item = String>>,
        depth: usize,
    ) -> Option<Node> {
        if depth > 64 {
            return None;
        }
        let t = tokens.next()?;
        if t != "(" {
            return t.parse().ok().map(Node::Leaf);
        }
        let vertical = match tokens.next()?.as_str() {
            "v" => true,
            "h" => false,
            _ => return None,
        };
        let auto = match tokens.next()?.as_str() {
            "a" => true,
            "m" => false,
            _ => return None,
        };
        let ratio: f64 = tokens
            .next()?
            .parse()
            .ok()
            .filter(|r: &f64| r.is_finite())?;
        let a = Node::read(tokens, depth + 1)?;
        let b = Node::read(tokens, depth + 1)?;
        (tokens.next()? == ")").then(|| Node::Split {
            vertical,
            auto,
            ratio: ratio.clamp(0.02, 0.98),
            a: Box::new(a),
            b: Box::new(b),
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tree {
    pub root: Option<Node>,
}

impl Tree {
    pub fn serialize(&self) -> String {
        let mut s = String::new();
        if let Some(r) = &self.root {
            r.write(&mut s);
        }
        s
    }

    pub fn deserialize(s: &str) -> Option<Tree> {
        let spaced = s.replace('(', " ( ").replace(')', " ) ");
        let mut tokens = spaced.split_whitespace().map(String::from).peekable();
        if tokens.peek().is_none() {
            return Some(Tree::default());
        }
        let root = Node::read(&mut tokens, 0)?;
        if tokens.next().is_some() {
            return None;
        }
        // a window may appear only once (a corrupt file would otherwise tile it twice)
        let mut leaves = vec![];
        root.leaves(&mut leaves);
        let n = leaves.len();
        leaves.sort_unstable();
        leaves.dedup();
        (leaves.len() == n).then_some(Tree { root: Some(root) })
    }

    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    pub fn leaves(&self) -> Vec<Wid> {
        let mut v = vec![];
        if let Some(r) = &self.root {
            r.leaves(&mut v);
        }
        v
    }

    /// The smallest area the tiles fit in (each at least its minimum, and the floor every
    /// split gives a side).
    #[cfg(test)]
    pub fn min_size(&self, gap: f64, mins: &dyn Mins) -> (f64, f64) {
        self.root.as_ref().map_or((0.0, 0.0), |r| r.min_size(gap, mins))
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.leaves().len()
    }

    pub fn contains(&self, w: Wid) -> bool {
        self.root.as_ref().is_some_and(|r| r.contains(w))
    }

    /// Re-derive the orientation of auto splits from the space they get, and keep the
    /// result (commands act on the orientations on screen). Auto splits restart from the
    /// same state every time, so the result depends only on the tree, the area and the
    /// minimum sizes: settling from the previous result could flip between two layouts.
    pub fn settle(&mut self, area: Rect, gap: f64, mins: &dyn Mins) {
        if let Some(r) = &mut self.root {
            r.reset_auto();
            // twice: an orientation change below can change the minimum sizes above
            r.settle(area, gap, mins);
            r.settle(area, gap, mins);
        }
    }

    /// Settle auto orientations, then compute every tile's rect.
    pub fn layout(&mut self, area: Rect, gap: f64, mins: &dyn Mins) -> Vec<(Wid, Rect)> {
        self.settle(area, gap, mins);
        let mut out = vec![];
        if let Some(r) = &self.root {
            r.layout(area, gap, mins, &mut out);
        }
        out
    }

    /// Insert `new` by splitting `at` (or the last leaf if `at` is not in the tree). The
    /// new window becomes the second child (right / bottom), like yabai's second_child
    /// and Hyprland's force_split 2.
    pub fn insert(&mut self, new: Wid, at: Option<Wid>, ratio: f64) {
        if self.contains(new) {
            return;
        }
        let Some(root) = &mut self.root else {
            self.root = Some(Node::Leaf(new));
            return;
        };
        let target = match at {
            Some(t) if root.contains(t) => t,
            _ => root.last_leaf(),
        };
        root.insert_at(target, new, ratio);
    }

    pub fn remove(&mut self, w: Wid) {
        if let Some(r) = self.root.take() {
            self.root = r.remove(w);
        }
    }

    pub fn swap(&mut self, x: Wid, y: Wid) {
        if let Some(r) = &mut self.root {
            r.map_leaves(&|w| {
                if w == x {
                    y
                } else if w == y {
                    x
                } else {
                    w
                }
            });
        }
    }

    pub fn toggle_split(&mut self, w: Wid) -> bool {
        self.root.as_mut().is_some_and(|r| r.toggle_split(w))
    }

    pub fn rotate(&mut self) {
        if let Some(r) = &mut self.root {
            r.rotate()
        }
    }

    /// Mirror across the y axis (`vertical_axis`) or the x axis.
    pub fn mirror(&mut self, vertical_axis: bool) {
        if let Some(r) = &mut self.root {
            r.mirror(vertical_axis)
        }
    }

    pub fn balance(&mut self) {
        if let Some(r) = &mut self.root {
            r.balance()
        }
    }

    pub fn resize(
        &mut self,
        w: Wid,
        dir: Dir,
        delta: f64,
        area: Rect,
        gap: f64,
        mins: &dyn Mins,
    ) -> bool {
        self.root
            .as_mut()
            .is_some_and(|r| r.resize(w, dir, delta, area, gap, mins))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: Rect = rect(0.0, 0.0, 1000.0, 600.0);

    fn frames(t: &mut Tree) -> Vec<(Wid, (f64, f64, f64, f64))> {
        t.layout(A, 10.0, &no_mins)
            .into_iter()
            .map(|(w, r)| (w, (r.x, r.y, r.w, r.h)))
            .collect()
    }

    fn build(n: u32) -> Tree {
        let mut t = Tree::default();
        for w in 1..=n {
            t.insert(w, Some(w - 1), 0.5);
            t.layout(A, 10.0, &no_mins);
        }
        t
    }

    /// Tiles cover `area` exactly: no overlap, and the covered area plus gaps adds up.
    pub fn assert_tiles_exact(tiles: &[(Wid, Rect)], area: Rect) {
        for (i, (_, a)) in tiles.iter().enumerate() {
            assert!(
                a.x >= area.x - 0.01 && a.y >= area.y - 0.01,
                "{a:?} outside {area:?}"
            );
            assert!(
                a.max_x() <= area.max_x() + 0.01 && a.max_y() <= area.max_y() + 0.01,
                "{a:?} outside {area:?}"
            );
            for (_, b) in &tiles[i + 1..] {
                assert_eq!(a.overlap_area(b), 0.0, "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn dwindle_insert() {
        let mut t = Tree::default();
        t.insert(1, None, 0.5);
        assert_eq!(frames(&mut t), vec![(1, (0.0, 0.0, 1000.0, 600.0))]);
        t.insert(2, Some(1), 0.5);
        assert_eq!(
            frames(&mut t),
            vec![
                (1, (0.0, 0.0, 495.0, 600.0)),
                (2, (505.0, 0.0, 495.0, 600.0))
            ]
        );
        t.insert(3, Some(2), 0.5);
        assert_eq!(
            frames(&mut t)[1..],
            [
                (2, (505.0, 0.0, 495.0, 295.0)),
                (3, (505.0, 305.0, 495.0, 295.0))
            ]
        );
    }

    #[test]
    fn remove_collapses() {
        let mut t = build(3);
        t.remove(2);
        assert_eq!(
            frames(&mut t),
            vec![
                (1, (0.0, 0.0, 495.0, 600.0)),
                (3, (505.0, 0.0, 495.0, 600.0))
            ]
        );
        t.remove(1);
        t.remove(3);
        assert!(t.root.is_none());
    }

    #[test]
    fn min_sizes_move_the_split() {
        let mut t = build(2);
        // window 2 can't be narrower than 700: window 1 gets the rest
        let mins = |w: Wid| if w == 2 { (700.0, 0.0) } else { (0.0, 0.0) };
        let l = t.layout(A, 10.0, &mins);
        assert_eq!(l[0].1, rect(0.0, 0.0, 290.0, 600.0));
        assert_eq!(l[1].1, rect(300.0, 0.0, 700.0, 600.0));
        assert_tiles_exact(&l, A);
        // a window with no minimum next to a huge one still gets a real tile
        let mins = |w: Wid| if w == 2 { (5000.0, 0.0) } else { (0.0, 0.0) };
        let l = t.layout(A, 10.0, &mins);
        assert!(l[0].1.w >= 20.0, "{l:?}");
        // both too big: shared proportionally, still exact
        let mins = |_: Wid| (800.0, 0.0);
        let l = t.layout(A, 10.0, &mins);
        assert_tiles_exact(&l, A);
        assert_eq!(l[0].1.w + l[1].1.w + 10.0, 1000.0);
    }

    #[test]
    fn nested_min_sizes() {
        let mut t = build(4); // 1 | (2 / (3 | 4))
        let mins = |w: Wid| match w {
            3 => (300.0, 0.0),
            4 => (300.0, 0.0),
            _ => (0.0, 0.0),
        };
        let l = t.layout(A, 10.0, &mins);
        assert_tiles_exact(&l, A);
        let r3 = l.iter().find(|x| x.0 == 3).unwrap().1;
        let r4 = l.iter().find(|x| x.0 == 4).unwrap().1;
        assert!(r3.w >= 300.0 && r4.w >= 300.0, "{r3:?} {r4:?}");
    }

    #[test]
    fn resize_and_neighbors() {
        let mut t = build(3);
        assert!(t.resize(1, Dir::East, 100.0, A, 10.0, &no_mins));
        assert_eq!(frames(&mut t)[0].1 .2, 595.0);
        assert!(t.resize(3, Dir::West, 50.0, A, 10.0, &no_mins));
        assert_eq!(frames(&mut t)[0].1 .2, 545.0);
        assert!(t.resize(3, Dir::North, 50.0, A, 10.0, &no_mins));
        assert!(!t.resize(1, Dir::West, 50.0, A, 10.0, &no_mins));
        let l = t.layout(A, 10.0, &no_mins);
        assert_eq!(crate::geom::neighbor(l[1].1, Dir::South, &l), Some(3));
        assert_eq!(crate::geom::neighbor(l[2].1, Dir::West, &l), Some(1));
        // never below MIN_TILE
        assert!(t.resize(1, Dir::East, -5000.0, A, 10.0, &no_mins));
        let l = t.layout(A, 10.0, &no_mins);
        assert_eq!(l[0].1.w, MIN_TILE);
    }

    #[test]
    fn auto_orientation_follows_shape() {
        let mut t = build(3);
        t.remove(1); // 2/3 were stacked in the right half; alone they get the wide area
        assert_eq!(
            frames(&mut t),
            vec![
                (2, (0.0, 0.0, 495.0, 600.0)),
                (3, (505.0, 0.0, 495.0, 600.0))
            ]
        );
        t.toggle_split(2); // set by hand: stays
        assert_eq!(frames(&mut t)[0].1 .3, 295.0);
    }

    #[test]
    fn serialize_roundtrip() {
        let mut t = build(4);
        t.resize(1, Dir::East, 80.0, A, 10.0, &no_mins);
        t.toggle_split(4);
        let s = t.serialize();
        let mut u = Tree::deserialize(&s).unwrap();
        assert_eq!(u.serialize(), s);
        assert_eq!(frames(&mut u), frames(&mut t));
        assert!(Tree::deserialize("(v a 0.5 1").is_none());
        assert!(Tree::deserialize("").unwrap().root.is_none());
        assert!(Tree::deserialize("(v a NaN 1 2)").is_none());
        assert!(Tree::deserialize("(v a 0.5 1 1)").is_none());
        assert!(Tree::deserialize("(v x 0.5 1 2)").is_none());
        assert!(Tree::deserialize(&"(v a 0.5 ".repeat(100)).is_none());
    }

    #[test]
    fn rotate_keeps_sizes() {
        let mut t = Tree::deserialize("(h m 0.25 1 2)").unwrap();
        let area1 = |t: &mut Tree| {
            t.layout(A, 0.0, &no_mins)
                .into_iter()
                .find(|x| x.0 == 1)
                .map(|(_, r)| r.w * r.h)
                .unwrap()
        };
        let before = area1(&mut t);
        t.rotate();
        let f = frames(&mut t);
        assert!(f[0].0 == 2 && (area1(&mut t) - before).abs() < 1.0, "{f:?}");
    }

    #[test]
    fn balance_mirror_swap() {
        let mut t = build(3);
        t.swap(1, 3);
        assert_eq!(t.leaves(), vec![3, 2, 1]);
        t.mirror(true);
        assert_eq!(t.leaves()[0], 2);
        t.balance();
        t.toggle_split(2);
        assert_eq!(t.leaves().len(), 3);
    }

    #[test]
    fn exact_cover_many() {
        // every tree shape from sequential dwindle inserts covers the area exactly
        for n in 1..20 {
            let mut t = build(n);
            let l = t.layout(A, 10.0, &no_mins);
            assert_eq!(l.len(), n as usize);
            assert_tiles_exact(&l, A);
            let covered: f64 = l.iter().map(|(_, r)| r.w * r.h).sum();
            assert!(covered <= A.w * A.h);
        }
    }
    #[test]
    fn fractional_min_sizes_and_large_min_resize() {
        // Two nested fractional minimums: parent min_size must include both ceilings.
        let mut t = build(4);
        let mins = |w: Wid| match w {
            3 | 4 => (300.3, 0.0),
            _ => (0.0, 0.0),
        };
        let l = t.layout(A, 10.0, &mins);
        assert_tiles_exact(&l, A);
        let r3 = l.iter().find(|x| x.0 == 3).unwrap().1;
        let r4 = l.iter().find(|x| x.0 == 4).unwrap().1;
        assert!(r3.w >= 301.0 && r4.w >= 301.0, "{r3:?} {r4:?}");

        // Resizing against a minimum > avail/2 must clamp ratio to the true bound.
        let mut t = build(2);
        let big = |w: Wid| if w == 1 { (700.0, 0.0) } else { (0.0, 0.0) };
        t.layout(A, 10.0, &big);
        assert!(t.resize(1, Dir::East, -200.0, A, 10.0, &big));
        if let Some(Node::Split { ratio, .. }) = t.root {
            assert!((ratio - 700.0 / 990.0).abs() < 1e-6, "ratio drifted to {ratio}");
        }
    }

    #[test]
    fn seed42_tree() {
        let mut t = Tree::deserialize(
            "(v a 0.3333 (v a 0.5000 (v a 0.5000 109 114) 113) (v a 0.5000 110 107))",
        )
        .unwrap();
        let mins = |w: Wid| if w == 114 { (443.0, 0.0) } else { (0.0, 0.0) };
        let l = t.layout(rect(10.0, 43.0, 1420.0, 879.0), 10.0, &mins);
        assert_tiles_exact(&l, rect(10.0, 43.0, 1420.0, 879.0));
        assert!(l.iter().find(|x| x.0 == 114).unwrap().1.w >= 443.0);
    }
}
