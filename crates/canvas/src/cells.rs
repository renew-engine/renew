//! Strokes composited once, on the GPU.
//!
//! A stroke's triangles overlap wherever it turns tighter than its half
//! width, crosses itself or is joined. Drawn one by one, a translucent
//! stroke would blend twice there. Instead the triangles are sorted into
//! small square cells of the screen, and each cell is drawn as one quad:
//! its fragment stage finds the triangles of that cell covering the pixel
//! and keeps the strongest coverage among them. Every pixel is written
//! once per stroke whatever the overlap, and a triangle costs three
//! corners of four floats (48 bytes) in a storage buffer rather than a
//! whole instance record.
//!
//! The work is bounded: a cell is split while it holds many triangles, a
//! cell at the smallest size holding more than [`DENSE_TRIANGLES`] is
//! refused (the caller then draws plain triangles), and the index lists
//! are held to a budget proportional to the triangle count.

use crate::tess::Tri;

/// A cell holding more triangles than this is split...
const LEAF_TRIANGLES: u32 = 24;
/// ...unless it is already this small, in pixels on a side.
const MIN_CELL: i32 = 8;
/// No cell is larger than this, in pixels on a side, so that a sparse
/// stroke does not shade a large empty quad.
const MAX_CELL: i32 = 64;
/// A smallest cell holding more triangles than this is too dense to
/// resolve per pixel.
pub(crate) const DENSE_TRIANGLES: u32 = 2048;

/// One square of the screen and the triangles that may cover it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Cell {
    /// Physical pixels: x0, y0, x1, y1.
    pub rect: [i32; 4],
    start: u32,
    /// How many triangles the cell holds.
    pub len: u32,
}

/// Reusable working storage for binning triangles into cells.
#[derive(Debug, Default)]
pub(crate) struct Binner {
    boxes: Vec<[f32; 4]>,
    /// (grid cell, triangle) for every triangle touching a cell of the
    /// first, coarse grid.
    pairs: Vec<(u32, u32)>,
    counts: Vec<u32>,
    index: Vec<u32>,
    stack: Vec<Cell>,
    /// The cells of the last [`Self::bin`], each holding at least one
    /// triangle.
    pub leaves: Vec<Cell>,
}

fn bounds(t: &Tri) -> [f32; 4] {
    let [a, b, c] = t.v;
    [
        a.x.min(b.x).min(c.x),
        a.y.min(b.y).min(c.y),
        a.x.max(b.x).max(c.x),
        a.y.max(b.y).max(c.y),
    ]
}

/// Whether triangle `t` (with bounding box `b`) touches the closed
/// rectangle `r`: no box axis and no triangle edge separates them.
/// False for a triangle with no area or a NaN corner.
fn overlaps(t: &Tri, b: [f32; 4], r: [f32; 4]) -> bool {
    if !(b[2] >= r[0] && b[0] <= r[2] && b[3] >= r[1] && b[1] <= r[3]) {
        return false;
    }
    let [p0, p1, p2] = t.v;
    let area = (p1.x - p0.x) * (p2.y - p0.y) - (p1.y - p0.y) * (p2.x - p0.x);
    if !(area != 0.0 && area.is_finite()) {
        return false;
    }
    let sign = area.signum();
    let corners = [(r[0], r[1]), (r[2], r[1]), (r[2], r[3]), (r[0], r[3])];
    for (a, b) in [(p0, p1), (p1, p2), (p2, p0)] {
        let outside = corners
            .iter()
            .all(|(x, y)| sign * ((b.x - a.x) * (y - a.y) - (b.y - a.y) * (x - a.x)) < 0.0);
        if outside {
            return false;
        }
    }
    true
}

fn as_f32(rect: [i32; 4]) -> [f32; 4] {
    rect.map(|v| v as f32)
}

impl Binner {
    /// The triangle indices of `cell`.
    pub(crate) fn indices(&self, cell: &Cell) -> &[u32] {
        let start = cell.start as usize;
        self.index
            .get(start..start + cell.len as usize)
            .unwrap_or(&[])
    }

    /// Sort `tris` into cells covering `region` (physical pixels). False
    /// when some part of the screen holds more triangles than a pixel can
    /// afford to look at, or the lists outgrow their budget; the cells
    /// are then not to be used.
    pub(crate) fn bin(&mut self, tris: &[Tri], region: [i32; 4]) -> bool {
        self.boxes.clear();
        self.pairs.clear();
        self.index.clear();
        self.stack.clear();
        self.leaves.clear();
        if !(region[2] > region[0] && region[3] > region[1]) || tris.len() >= u32::MAX as usize {
            return true;
        }
        let budget = tris.len().saturating_mul(12).saturating_add(65_536);
        // First a grid of the largest cells: each triangle is tested only
        // against the cells its box reaches, then counted into place.
        let columns = (region[2] - region[0] + MAX_CELL - 1) / MAX_CELL;
        let rows = (region[3] - region[1] + MAX_CELL - 1) / MAX_CELL;
        let cell_rect = |column: i32, row: i32| {
            let x0 = region[0] + column * MAX_CELL;
            let y0 = region[1] + row * MAX_CELL;
            [
                x0,
                y0,
                (x0 + MAX_CELL).min(region[2]),
                (y0 + MAX_CELL).min(region[3]),
            ]
        };
        for (i, t) in tris.iter().enumerate() {
            let b = bounds(t);
            self.boxes.push(b);
            // Written so that a NaN box reaches no cell.
            if !(b[2] >= region[0] as f32
                && b[0] <= region[2] as f32
                && b[3] >= region[1] as f32
                && b[1] <= region[3] as f32)
            {
                continue;
            }
            let first =
                |v: f32, lo: i32| ((v - lo as f32) / MAX_CELL as f32).floor().max(0.0) as i32;
            let (c0, r0) = (first(b[0], region[0]), first(b[1], region[1]));
            let (c1, r1) = (
                first(b[2], region[0]).min(columns - 1),
                first(b[3], region[1]).min(rows - 1),
            );
            for row in r0..=r1 {
                for column in c0..=c1 {
                    if overlaps(t, b, as_f32(cell_rect(column, row))) {
                        self.pairs.push(((row * columns + column) as u32, i as u32));
                    }
                }
            }
            if self.pairs.len() > budget {
                return false;
            }
        }
        let cells = (columns * rows) as usize;
        self.counts.clear();
        self.counts.resize(cells + 1, 0);
        for (cell, _) in &self.pairs {
            self.counts[*cell as usize + 1] += 1;
        }
        for k in 1..=cells {
            self.counts[k] += self.counts[k - 1];
        }
        self.index.resize(self.pairs.len(), 0);
        for (cell, tri) in &self.pairs {
            let at = &mut self.counts[*cell as usize];
            self.index[*at as usize] = *tri;
            *at += 1;
        }
        // `counts[k]` is now where cell k ends; cell k starts where k - 1
        // ended.
        for (k, (column, row)) in (0..rows)
            .flat_map(|row| (0..columns).map(move |column| (column, row)))
            .enumerate()
        {
            let end = self.counts[k];
            let start = if k == 0 { 0 } else { self.counts[k - 1] };
            self.stack.push(Cell {
                rect: cell_rect(column, row),
                start,
                len: end - start,
            });
        }
        while let Some(cell) = self.stack.pop() {
            if cell.len == 0 {
                continue;
            }
            let [x0, y0, x1, y1] = cell.rect;
            let (w, h) = (x1 - x0, y1 - y0);
            let small = w <= MIN_CELL && h <= MIN_CELL;
            if small || (cell.len <= LEAF_TRIANGLES && w <= MAX_CELL && h <= MAX_CELL) {
                if cell.len > DENSE_TRIANGLES {
                    return false;
                }
                self.leaves.push(cell);
                continue;
            }
            // Halve each side that is still larger than the smallest cell.
            let xm = if w > MIN_CELL { x0 + w / 2 } else { x1 };
            let ym = if h > MIN_CELL { y0 + h / 2 } else { y1 };
            for child in [
                [x0, y0, xm, ym],
                [xm, y0, x1, ym],
                [x0, ym, xm, y1],
                [xm, ym, x1, y1],
            ] {
                if child[2] <= child[0] || child[3] <= child[1] {
                    continue;
                }
                let r = as_f32(child);
                let start = self.index.len();
                for k in cell.start..cell.start + cell.len {
                    let Some(&i) = self.index.get(k as usize) else {
                        break;
                    };
                    if let (Some(t), Some(b)) = (tris.get(i as usize), self.boxes.get(i as usize))
                        && overlaps(t, *b, r)
                    {
                        self.index.push(i);
                    }
                }
                if self.index.len() > budget {
                    return false;
                }
                self.stack.push(Cell {
                    rect: child,
                    start: start as u32,
                    len: (self.index.len() - start) as u32,
                });
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tess::TriVertex;

    fn tri(points: [(f32, f32); 3]) -> Tri {
        Tri {
            v: points.map(|(x, y)| TriVertex {
                x,
                y,
                s: 0.0,
                end: 1.0e4,
            }),
        }
    }

    #[test]
    fn every_pixel_a_triangle_covers_lies_in_a_cell_that_lists_it() {
        // A long thin diagonal pair and a small one: the diagonal must not
        // drag the whole screen into its cells, and nothing may be lost.
        let tris = [
            tri([(2.0, 3.0), (500.0, 300.0), (501.0, 302.0)]),
            tri([(2.0, 3.0), (501.0, 302.0), (3.0, 5.0)]),
            tri([(40.0, 200.0), (60.0, 200.0), (50.0, 220.0)]),
        ];
        let mut binner = Binner::default();
        assert!(binner.bin(&tris, [0, 0, 512, 512]));
        let shaded: i64 = binner
            .leaves
            .iter()
            .map(|c| i64::from(c.rect[2] - c.rect[0]) * i64::from(c.rect[3] - c.rect[1]))
            .sum();
        assert!(shaded < 512 * 512 / 4, "{shaded} pixels shaded");
        for (i, t) in tris.iter().enumerate() {
            let [a, b, c] = t.v;
            for k in 0..64 {
                let (u, v) = ((k % 8) as f32 / 8.0, (k / 8) as f32 / 8.0);
                if u + v > 1.0 {
                    continue;
                }
                let x = a.x + (b.x - a.x) * u + (c.x - a.x) * v;
                let y = a.y + (b.y - a.y) * u + (c.y - a.y) * v;
                let (px, py) = (x.floor() as i32, y.floor() as i32);
                let listed = binner.leaves.iter().any(|cell| {
                    let r = cell.rect;
                    px >= r[0]
                        && px < r[2]
                        && py >= r[1]
                        && py < r[3]
                        && binner.indices(cell).contains(&(i as u32))
                });
                assert!(listed, "triangle {i} at ({x}, {y}) has no cell");
            }
        }
    }

    #[test]
    fn too_many_triangles_on_one_spot_are_refused_and_hostile_ones_dropped() {
        let pile: Vec<Tri> = (0..3_000)
            .map(|_| tri([(10.0, 10.0), (14.0, 10.0), (10.0, 14.0)]))
            .collect();
        let mut binner = Binner::default();
        assert!(!binner.bin(&pile, [0, 0, 64, 64]));
        let wild = [
            tri([(f32::NAN, 0.0), (5.0, 5.0), (0.0, 9.0)]),
            tri([(1.0, 1.0), (1.0, 1.0), (1.0, 1.0)]),
            tri([(-1.0e30, 0.0), (1.0e30, 1.0), (0.0, f32::INFINITY)]),
        ];
        assert!(binner.bin(&wild, [0, 0, 64, 64]));
        assert!(binner.leaves.iter().all(|c| binner.indices(c).len() <= 1));
        assert!(binner.bin(&wild, [5, 5, 5, 9]));
        assert!(binner.leaves.is_empty());
    }

    /// A triangle reaching well past every side of `region`.
    fn cover(region: [i32; 4]) -> Tri {
        let (x0, y0) = (region[0] as f32 - 10.0, region[1] as f32 - 10.0);
        let reach = 3.0 * (region[2] - region[0]).max(region[3] - region[1]) as f32;
        tri([(x0, y0), (x0 + reach, y0), (x0, y0 + reach)])
    }

    #[test]
    fn index_lists_that_outgrow_their_budget_are_refused() {
        let mut binner = Binner::default();
        // One triangle over a screen of nearly 100 000 coarse cells lists
        // more cell entries than the budget allows.
        let huge = [0, 0, 20_000, 20_000];
        assert!(!binner.bin(&[cover(huge)], huge));
        // Thirty over 2 000 coarse cells stay inside the first budget, but
        // every cell holds more than a leaf may, and splitting each down
        // to the smallest cells copies the lists past it.
        let wide = [0, 0, 64 * 50, 64 * 40];
        let pile = vec![cover(wide); 30];
        assert!(!binner.bin(&pile, wide));
        // Twenty-four of them are leaves at the coarse size: accepted.
        assert!(binner.bin(&pile[..24], wide));
        assert_eq!(binner.leaves.len(), 50 * 40);
        assert!(binner.leaves.iter().all(|c| c.len == 24));
    }
}
