//! A dynamic AABB tree: the broadphase's bounding volume hierarchy.
//!
//! Leaves hold the fattened bounds of one shape each; internal nodes hold
//! the union of their children and the union of their children's layer
//! bits, so a query by layer mask prunes whole subtrees. Insertion descends
//! by the perimeter heuristic and the tree is kept balanced by rotations, so
//! its height stays logarithmic. Every operation is a pure function of the
//! sequence of operations before it, and queries visit nodes in a fixed
//! order, so the tree is deterministic.

use renew_fixed::{Aabb2, Fixed, Vec2};

const NULL: i32 = -1;
/// Depth of the traversal stack. A balanced tree of a million leaves is
/// about thirty levels deep.
const STACK: usize = 256;

#[derive(Clone, Copy, Debug)]
struct Node {
    aabb: Aabb2,
    layer: u32,
    /// Parent, or the next free node while on the free list.
    parent: i32,
    child1: i32,
    child2: i32,
    /// The shape index a leaf stands for.
    user: u32,
    /// Leaf = 0; free = -1.
    height: i32,
}

impl Node {
    const EMPTY: Self = Self {
        aabb: Aabb2::EMPTY,
        layer: 0,
        parent: NULL,
        child1: NULL,
        child2: NULL,
        user: u32::MAX,
        height: -1,
    };

    fn is_leaf(&self) -> bool {
        self.child1 == NULL
    }
}

/// The bounding volume hierarchy over one class of shapes.
#[derive(Clone, Debug)]
pub(crate) struct DynamicTree {
    nodes: Vec<Node>,
    root: i32,
    free: i32,
    leaves: usize,
}

impl Default for DynamicTree {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            root: NULL,
            free: NULL,
            leaves: 0,
        }
    }
}

fn perimeter(b: Aabb2) -> Fixed {
    let w = b.max.x - b.min.x;
    let h = b.max.y - b.min.y;
    (w + h) * Fixed::TWO
}

fn overlaps(a: &Aabb2, b: &Aabb2) -> bool {
    !(a.max.x < b.min.x || b.max.x < a.min.x || a.max.y < b.min.y || b.max.y < a.min.y)
}

impl DynamicTree {
    /// Number of leaves.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.leaves
    }

    fn allocate(&mut self) -> i32 {
        if self.free == NULL {
            self.nodes.push(Node::EMPTY);
            return (self.nodes.len() - 1) as i32;
        }
        let id = self.free;
        self.free = self.nodes[id as usize].parent;
        self.nodes[id as usize] = Node::EMPTY;
        id
    }

    fn release(&mut self, id: i32) {
        let node = &mut self.nodes[id as usize];
        *node = Node::EMPTY;
        node.parent = self.free;
        self.free = id;
    }

    /// Adds a leaf with bounds `aabb` for shape `user`; returns its proxy id.
    pub fn create_proxy(&mut self, aabb: Aabb2, layer: u32, user: u32) -> i32 {
        let id = self.allocate();
        {
            let node = &mut self.nodes[id as usize];
            node.aabb = aabb;
            node.layer = layer;
            node.user = user;
            node.height = 0;
        }
        self.insert_leaf(id);
        self.leaves += 1;
        id
    }

    /// Removes a leaf.
    pub fn destroy_proxy(&mut self, id: i32) {
        if id < 0 || id as usize >= self.nodes.len() || self.nodes[id as usize].height != 0 {
            debug_assert!(false, "destroy_proxy on a node {id} that is not a leaf");
            return;
        }
        self.remove_leaf(id);
        self.release(id);
        self.leaves -= 1;
    }

    /// Gives a leaf new bounds, re-inserting it.
    pub fn move_proxy(&mut self, id: i32, aabb: Aabb2) {
        if id < 0 || id as usize >= self.nodes.len() {
            return;
        }
        self.remove_leaf(id);
        self.nodes[id as usize].aabb = aabb;
        self.insert_leaf(id);
    }

    /// Changes the layer bits of a leaf and refreshes its ancestors.
    pub fn set_layer(&mut self, id: i32, layer: u32) {
        if id < 0 || id as usize >= self.nodes.len() {
            return;
        }
        self.nodes[id as usize].layer = layer;
        let mut index = self.nodes[id as usize].parent;
        while index != NULL {
            let n = self.nodes[index as usize];
            self.nodes[index as usize].layer =
                self.nodes[n.child1 as usize].layer | self.nodes[n.child2 as usize].layer;
            index = n.parent;
        }
    }

    fn insert_leaf(&mut self, leaf: i32) {
        if self.root == NULL {
            self.root = leaf;
            self.nodes[leaf as usize].parent = NULL;
            return;
        }
        let leaf_box = self.nodes[leaf as usize].aabb;
        // Descend toward the cheapest sibling by the perimeter heuristic.
        let mut index = self.root;
        while !self.nodes[index as usize].is_leaf() {
            let node = self.nodes[index as usize];
            let area = perimeter(node.aabb);
            let combined = perimeter(node.aabb.union(leaf_box));
            // Cost of making a new parent here, and the inherited cost of
            // pushing the leaf further down.
            let cost = combined * Fixed::TWO;
            let inheritance = (combined - area) * Fixed::TWO;
            let child_cost = |child: &Node| -> Fixed {
                let joined = child.aabb.union(leaf_box);
                if child.is_leaf() {
                    perimeter(joined) + inheritance
                } else {
                    perimeter(joined) - perimeter(child.aabb) + inheritance
                }
            };
            let c1 = self.nodes[node.child1 as usize];
            let c2 = self.nodes[node.child2 as usize];
            let cost1 = child_cost(&c1);
            let cost2 = child_cost(&c2);
            if cost < cost1 && cost < cost2 {
                break;
            }
            index = if cost1 <= cost2 {
                node.child1
            } else {
                node.child2
            };
        }
        let sibling = index;
        let old_parent = self.nodes[sibling as usize].parent;
        let new_parent = self.allocate();
        {
            let sib = self.nodes[sibling as usize];
            let leaf_node = self.nodes[leaf as usize];
            let node = &mut self.nodes[new_parent as usize];
            node.parent = old_parent;
            node.aabb = sib.aabb.union(leaf_box);
            node.layer = sib.layer | leaf_node.layer;
            node.height = sib.height + 1;
            node.child1 = sibling;
            node.child2 = leaf;
        }
        if old_parent == NULL {
            self.root = new_parent;
        } else if self.nodes[old_parent as usize].child1 == sibling {
            self.nodes[old_parent as usize].child1 = new_parent;
        } else {
            self.nodes[old_parent as usize].child2 = new_parent;
        }
        self.nodes[sibling as usize].parent = new_parent;
        self.nodes[leaf as usize].parent = new_parent;
        self.refit_from(new_parent);
    }

    fn remove_leaf(&mut self, leaf: i32) {
        if leaf == self.root {
            self.root = NULL;
            return;
        }
        let parent = self.nodes[leaf as usize].parent;
        let grand = self.nodes[parent as usize].parent;
        let sibling = if self.nodes[parent as usize].child1 == leaf {
            self.nodes[parent as usize].child2
        } else {
            self.nodes[parent as usize].child1
        };
        if grand == NULL {
            self.root = sibling;
            self.nodes[sibling as usize].parent = NULL;
            self.release(parent);
        } else {
            if self.nodes[grand as usize].child1 == parent {
                self.nodes[grand as usize].child1 = sibling;
            } else {
                self.nodes[grand as usize].child2 = sibling;
            }
            self.nodes[sibling as usize].parent = grand;
            self.release(parent);
            self.refit_from(grand);
        }
    }

    /// Walks up from `index`, rebalancing and refreshing bounds, layers and
    /// heights.
    fn refit_from(&mut self, start: i32) {
        let mut index = start;
        while index != NULL {
            index = self.balance(index);
            let n = self.nodes[index as usize];
            let c1 = self.nodes[n.child1 as usize];
            let c2 = self.nodes[n.child2 as usize];
            let node = &mut self.nodes[index as usize];
            node.height = 1 + c1.height.max(c2.height);
            node.aabb = c1.aabb.union(c2.aabb);
            node.layer = c1.layer | c2.layer;
            index = node.parent;
        }
    }

    /// An AVL rotation at `a` if its children differ in height by more than
    /// one. Returns the node now at `a`'s position.
    fn balance(&mut self, ia: i32) -> i32 {
        let a = self.nodes[ia as usize];
        if a.is_leaf() || a.height < 2 {
            return ia;
        }
        let ib = a.child1;
        let ic = a.child2;
        let balance = self.nodes[ic as usize].height - self.nodes[ib as usize].height;
        if balance > 1 {
            return self.rotate_up(ia, ic, ib);
        }
        if balance < -1 {
            return self.rotate_up(ia, ib, ic);
        }
        ia
    }

    /// Lifts the taller child `ic` of `ia` above it; `ib` is the other child.
    fn rotate_up(&mut self, ia: i32, ic: i32, ib: i32) -> i32 {
        let c = self.nodes[ic as usize];
        let i_f = c.child1;
        let i_g = c.child2;
        // C takes A's place.
        self.nodes[ic as usize].child1 = ia;
        self.nodes[ic as usize].parent = self.nodes[ia as usize].parent;
        self.nodes[ia as usize].parent = ic;
        let c_parent = self.nodes[ic as usize].parent;
        if c_parent == NULL {
            self.root = ic;
        } else if self.nodes[c_parent as usize].child1 == ia {
            self.nodes[c_parent as usize].child1 = ic;
        } else {
            self.nodes[c_parent as usize].child2 = ic;
        }
        let a_keeps_c_slot = self.nodes[ia as usize].child2 == ic;
        let (keep, give) = if self.nodes[i_f as usize].height > self.nodes[i_g as usize].height {
            (i_f, i_g)
        } else {
            (i_g, i_f)
        };
        self.nodes[ic as usize].child2 = keep;
        if a_keeps_c_slot {
            self.nodes[ia as usize].child2 = give;
        } else {
            self.nodes[ia as usize].child1 = give;
        }
        self.nodes[give as usize].parent = ia;
        let _ = ib;
        // Refresh A, then C.
        for id in [ia, ic] {
            let n = self.nodes[id as usize];
            let c1 = self.nodes[n.child1 as usize];
            let c2 = self.nodes[n.child2 as usize];
            let node = &mut self.nodes[id as usize];
            node.aabb = c1.aabb.union(c2.aabb);
            node.layer = c1.layer | c2.layer;
            node.height = 1 + c1.height.max(c2.height);
        }
        ic
    }

    /// Visits leaves overlapping `aabb`, pruning by layer when a mask is
    /// supplied. Without a mask, even layer zero can match a group override.
    /// The visitor returns `false` to stop.
    pub fn query(&self, aabb: &Aabb2, mask: Option<u32>, mut visit: impl FnMut(i32, u32) -> bool) {
        if self.root == NULL {
            return;
        }
        let mut stack = [NULL; STACK];
        let mut top = 1;
        stack[0] = self.root;
        while top > 0 {
            top -= 1;
            let id = stack[top];
            let node = &self.nodes[id as usize];
            if mask.is_some_and(|bits| node.layer & bits == 0) || !overlaps(&node.aabb, aabb) {
                continue;
            }
            if node.is_leaf() {
                if !visit(id, node.user) {
                    return;
                }
            } else if top + 2 <= STACK {
                stack[top] = node.child1;
                stack[top + 1] = node.child2;
                top += 2;
            }
        }
    }

    /// Visits leaves whose bounds the segment `origin + t·translation`,
    /// `t ∈ [0, max_fraction]`, may cross. The visitor returns the new
    /// maximum fraction: the input to keep going, a smaller value to clip,
    /// zero to stop.
    pub fn ray_cast(
        &self,
        origin: Vec2,
        translation: Vec2,
        max_fraction: Fixed,
        mask: u32,
        mut visit: impl FnMut(i32, u32, Fixed) -> Fixed,
    ) {
        if self.root == NULL {
            return;
        }
        let mut max_t = max_fraction;
        let ray = renew_fixed::Ray2::new(origin, translation);
        let mut stack = [NULL; STACK];
        let mut top = 1;
        stack[0] = self.root;
        while top > 0 {
            top -= 1;
            let id = stack[top];
            let node = &self.nodes[id as usize];
            if node.layer & mask == 0 {
                continue;
            }
            if node.aabb.ray_cast(&ray, max_t).is_none() && !node.aabb.contains(origin) {
                continue;
            }
            if node.is_leaf() {
                let result = visit(id, node.user, max_t);
                if result <= Fixed::ZERO {
                    return;
                }
                max_t = max_t.min(result);
            } else if top + 2 <= STACK {
                stack[top] = node.child1;
                stack[top + 1] = node.child2;
                top += 2;
            }
        }
    }

    /// Height of the tree (0 for a single leaf, -1 when empty).
    #[cfg(test)]
    pub fn height(&self) -> i32 {
        if self.root == NULL {
            -1
        } else {
            self.nodes[self.root as usize].height
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(x: i32, y: i32) -> Aabb2 {
        Aabb2::new(Vec2::from_ints(x, y), Vec2::from_ints(x + 1, y + 1))
    }

    #[test]
    fn query_finds_overlaps_and_tree_stays_balanced() {
        let mut tree = DynamicTree::default();
        let mut ids = Vec::new();
        for i in 0..200 {
            ids.push(tree.create_proxy(bx(i * 2, 0), 1, i as u32));
        }
        assert!(tree.height() <= 12, "height {}", tree.height());
        let mut found = Vec::new();
        tree.query(&bx(10, 0), Some(u32::MAX), |_, user| {
            found.push(user);
            true
        });
        found.sort_unstable();
        assert_eq!(found, vec![5]);
        for id in ids.iter().take(100) {
            tree.destroy_proxy(*id);
        }
        assert_eq!(tree.len(), 100);
        tree.move_proxy(ids[150], bx(10, 0));

        // The moved leaf appears only through matching masks.
        for (mask, expected) in [(u32::MAX, vec![150]), (2, Vec::new())] {
            let mut found = Vec::new();
            tree.query(&bx(10, 0), Some(mask), |_, user| {
                found.push(user);
                true
            });
            assert_eq!(found, expected);
        }
    }

    #[test]
    fn ray_visits_crossed_leaves() {
        let mut tree = DynamicTree::default();
        for i in 0..20 {
            tree.create_proxy(bx(i * 3, 0), 1, i as u32);
        }
        let mut hits = Vec::new();
        tree.ray_cast(
            Vec2::new(Fixed::from_int(-5), Fixed::HALF),
            Vec2::from_ints(100, 0),
            Fixed::ONE,
            u32::MAX,
            |_, user, t| {
                hits.push(user);
                t
            },
        );
        hits.sort_unstable();
        assert_eq!(hits.len(), 20);
    }

    #[test]
    fn empty_tree_bad_ids_and_early_exit() {
        let mut tree = DynamicTree::default();
        assert_eq!(tree.height(), -1);
        tree.set_layer(-1, 1);
        tree.move_proxy(-1, bx(0, 0));
        for i in 0..4 {
            tree.create_proxy(bx(0, 0), 1, i);
        }
        let mut calls = 0;
        tree.query(&bx(0, 0), None, |_, _| {
            calls += 1;
            false
        });
        assert_eq!(calls, 1);
        tree.ray_cast(-Vec2::X, Vec2::from_ints(3, 0), Fixed::ONE, 1, |_, _, _| {
            calls += 1;
            Fixed::ZERO
        });
        assert_eq!(calls, 2);
    }
}
