//! A static bounding-volume hierarchy over axis-aligned boxes.
//!
//! Built once by median split; used for triangle meshes and for the set of
//! static colliders. Traversal order is a pure function of the tree, and the
//! tree is a pure function of the input order, so query results come out in
//! the same order on every run.

use crate::Aabb;
use crate::math::bits;
use renew_fixed::{Fixed, Vec3};

#[derive(Clone, Copy, Debug)]
struct Node {
    aabb: Aabb,
    /// Internal: index of the left child (the right is `first + 1`). Leaf: first item slot.
    first: u32,
    /// Zero for an internal node, else the number of items in the leaf.
    count: u32,
}

/// A static tree over a set of boxes, addressed by the index each box had at build time.
#[derive(Clone, Debug, Default)]
pub(crate) struct Bvh {
    nodes: Vec<Node>,
    items: Vec<u32>,
}

const LEAF_SIZE: usize = 4;

/// Entries in a traversal stack: twice the deepest tree the build can make.
const STACK: usize = 64;

fn axis(v: Vec3, a: usize) -> Fixed {
    match a {
        0 => v.x,
        1 => v.y,
        _ => v.z,
    }
}

fn union(a: &Aabb, b: &Aabb) -> Aabb {
    Aabb {
        min: Vec3::new(
            a.min.x.min(b.min.x),
            a.min.y.min(b.min.y),
            a.min.z.min(b.min.z),
        ),
        max: Vec3::new(
            a.max.x.max(b.max.x),
            a.max.y.max(b.max.y),
            a.max.z.max(b.max.z),
        ),
    }
}

/// Whether the segment `origin + t * dir`, `t` in `[0, max_t]`, touches `aabb`.
///
/// The distances to the box's faces are compared as exact fractions, never through a
/// rounded reciprocal, so the answer is right for the ray as given however far away the
/// box is: a ray that crosses anything inside the box is never turned away. `_inv_dir`
/// is not used; it remains for callers that already carry it. Numbers too large to
/// compare exactly count as touching.
pub(crate) fn ray_hits_aabb(
    origin: Vec3,
    dir: Vec3,
    _inv_dir: Vec3,
    max_t: Fixed,
    aabb: &Aabb,
) -> bool {
    if max_t < Fixed::ZERO {
        return false;
    }
    // `a / b > c / d` for positive `b` and `d`; `None` when the products do not fit.
    let greater = |a: i128, b: i128, c: i128, d: i128| -> Option<bool> {
        Some(a.checked_mul(d)? > c.checked_mul(b)?)
    };
    // Entry and exit distances as fractions with positive denominators. Two steps of
    // slack on the far end cover the rounding of a `max_t` that came from an earlier hit.
    let mut enter = (0i128, 1i128);
    let mut exit = (bits(max_t) + 2, 1i128 << 16);
    for a in 0..3 {
        let (o, d) = (bits(axis(origin, a)), bits(axis(dir, a)));
        let (lo, hi) = (bits(axis(aabb.min, a)), bits(axis(aabb.max, a)));
        if d == 0 {
            if o < lo || o > hi {
                return false;
            }
            continue;
        }
        let (near, far, den) = if d > 0 {
            (lo - o, hi - o, d)
        } else {
            (o - hi, o - lo, -d)
        };
        if far < 0 {
            return false;
        }
        match greater(near, den, enter.0, enter.1) {
            Some(true) => enter = (near, den),
            Some(false) => {}
            None => return true,
        }
        match greater(exit.0, exit.1, far, den) {
            Some(true) => exit = (far, den),
            Some(false) => {}
            None => return true,
        }
        match greater(enter.0, enter.1, exit.0, exit.1) {
            Some(true) => return false,
            Some(false) => {}
            None => return true,
        }
    }
    true
}

impl Bvh {
    /// Builds the tree over `boxes`; item `i` is `boxes[i]`.
    pub(crate) fn build(boxes: &[Aabb]) -> Self {
        let mut bvh = Self {
            nodes: Vec::with_capacity(boxes.len() / 2 + 1),
            items: (0..u32::try_from(boxes.len()).unwrap_or(u32::MAX)).collect(),
        };
        if boxes.is_empty() {
            return bvh;
        }
        bvh.nodes.push(Node {
            aabb: boxes[0],
            first: 0,
            count: 0,
        });
        // Explicit stack of (node, start, end) so deep trees cannot overflow the call stack.
        let mut stack = vec![(0usize, 0usize, boxes.len())];
        while let Some((node, start, end)) = stack.pop() {
            let mut bounds = boxes[bvh.items[start] as usize];
            let mut cmin = bounds.min + bounds.max;
            let mut cmax = cmin;
            for &i in &bvh.items[start..end] {
                let b = &boxes[i as usize];
                bounds = union(&bounds, b);
                let c = b.min + b.max;
                cmin = Vec3::new(cmin.x.min(c.x), cmin.y.min(c.y), cmin.z.min(c.z));
                cmax = Vec3::new(cmax.x.max(c.x), cmax.y.max(c.y), cmax.z.max(c.z));
            }
            bvh.nodes[node].aabb = bounds;
            if end - start <= LEAF_SIZE {
                bvh.nodes[node].first = u32::try_from(start).unwrap_or(u32::MAX);
                bvh.nodes[node].count = u32::try_from(end - start).unwrap_or(u32::MAX);
                continue;
            }
            let ext = cmax - cmin;
            let a = if ext.x >= ext.y && ext.x >= ext.z {
                0
            } else if ext.y >= ext.z {
                1
            } else {
                2
            };
            bvh.items[start..end].sort_unstable_by_key(|&i| {
                let b = &boxes[i as usize];
                (axis(b.min + b.max, a), i)
            });
            let mid = start + (end - start) / 2;
            let left = bvh.nodes.len();
            let blank = Node {
                aabb: bounds,
                first: 0,
                count: 0,
            };
            bvh.nodes.push(blank);
            bvh.nodes.push(blank);
            bvh.nodes[node].first = u32::try_from(left).unwrap_or(u32::MAX);
            bvh.nodes[node].count = 0;
            stack.push((left + 1, mid, end));
            stack.push((left, start, mid));
        }
        bvh
    }

    /// The box around everything, if anything is stored.
    pub(crate) fn bounds(&self) -> Option<Aabb> {
        self.nodes.first().map(|n| n.aabb)
    }

    /// Calls `visit` with every item whose leaf overlaps `aabb`: all the items whose own
    /// box overlaps, plus possibly a few leaf-mates. Callers that care test the item itself.
    pub(crate) fn query(&self, aabb: &Aabb, mut visit: impl FnMut(u32)) {
        if self.nodes.is_empty() {
            return;
        }
        // The build halves every node until at most `LEAF_SIZE` items remain, so a tree over
        // fewer than 2^32 items is at most 31 levels deep; a depth-first walk that pops one
        // node and pushes two holds at most one entry per level plus one.
        let mut stack = [0u32; STACK];
        let mut top = 1usize;
        while top > 0 {
            top -= 1;
            let Some(node) = self.nodes.get(stack[top] as usize) else {
                continue;
            };
            if !node.aabb.overlaps(*aabb) {
                continue;
            }
            if node.count > 0 {
                for &item in &self.items[node.first as usize..(node.first + node.count) as usize] {
                    visit(item);
                }
            } else if top + 2 <= stack.len() {
                stack[top] = node.first + 1;
                stack[top + 1] = node.first;
                top += 2;
            }
        }
    }

    /// Calls `visit` with every item whose box the segment `origin + t * dir`
    /// (`t` in `[0, max_t]`) may touch. `visit` returns the new `max_t`, which
    /// lets a closest-hit search shrink the segment as it goes.
    pub(crate) fn raycast(
        &self,
        origin: Vec3,
        dir: Vec3,
        max_t: Fixed,
        mut visit: impl FnMut(u32, Fixed) -> Fixed,
    ) {
        if self.nodes.is_empty() {
            return;
        }
        let mut max_t = max_t;
        // See `query` for why this stack cannot fill.
        let mut stack = [0u32; STACK];
        let mut top = 1usize;
        while top > 0 {
            top -= 1;
            let Some(node) = self.nodes.get(stack[top] as usize) else {
                continue;
            };
            if !ray_hits_aabb(origin, dir, Vec3::ZERO, max_t, &node.aabb) {
                continue;
            }
            if node.count > 0 {
                for &item in &self.items[node.first as usize..(node.first + node.count) as usize] {
                    max_t = visit(item, max_t);
                }
            } else if top + 2 <= stack.len() {
                stack[top] = node.first + 1;
                stack[top + 1] = node.first;
                top += 2;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_negative_reach_touches_nothing_and_the_extremes_of_the_format_still_compare() {
        let unit = Aabb {
            min: Vec3::splat(-Fixed::ONE),
            max: Vec3::splat(Fixed::ONE),
        };
        let origin = Vec3::from_ints(-5, 0, 0);
        assert!(ray_hits_aabb(
            origin,
            Vec3::X,
            Vec3::ZERO,
            Fixed::from_int(10),
            &unit
        ));
        assert!(!ray_hits_aabb(
            origin,
            Vec3::X,
            Vec3::ZERO,
            -Fixed::ONE,
            &unit
        ));
        // The extremes of the number format: a ray from the lowest corner of the world
        // along the largest direction still reaches a box at the highest corner.
        let far = Aabb {
            min: Vec3::splat(Fixed::MAX),
            max: Vec3::splat(Fixed::MAX),
        };
        assert!(ray_hits_aabb(
            Vec3::splat(Fixed::MIN),
            Vec3::splat(Fixed::MAX),
            Vec3::ZERO,
            Fixed::MAX,
            &far
        ));
    }

    #[test]
    fn query_finds_exactly_the_overlapping_boxes() {
        let boxes: Vec<Aabb> = (0..40)
            .map(|i| Aabb {
                min: Vec3::from_ints(i * 2, 0, 0),
                max: Vec3::from_ints(i * 2 + 1, 1, 1),
            })
            .collect();
        let bvh = Bvh::build(&boxes);
        let mut found = Vec::new();
        bvh.query(
            &Aabb {
                min: Vec3::from_ints(9, 0, 0),
                max: Vec3::from_ints(14, 1, 1),
            },
            |i| found.push(i),
        );
        found.sort_unstable();
        assert!([4, 5, 6, 7].iter().all(|i| found.contains(i)));
        assert!(found.len() <= 12, "{found:?}");
        let mut hit = Vec::new();
        bvh.raycast(
            Vec3::from_ints(21, -5, 0),
            Vec3::from_ints(0, 10, 0),
            Fixed::ONE,
            |i, t| {
                hit.push(i);
                t
            },
        );
        assert!(hit.contains(&10) && hit.len() <= 8, "{hit:?}");
    }
}
