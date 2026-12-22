//! The minimum partition of a set of cells into rectangles.
//!
//! A union of grid cells is a rectilinear polygon (possibly with holes, possibly several). Its
//! fewest-rectangles partition is found from its reflex (inner) corners: a cut joining two
//! reflex corners on one line removes two of them at once, so the partition uses as many such
//! chords as possible without two crossing, then one cut from every reflex corner left over.
//! The largest set of non-crossing chords is a maximum independent set in the bipartite graph
//! of horizontal against vertical chords (they cross only across orientations), found through
//! a maximum matching and König's theorem. The number of rectangles is then minimal.

use crate::coord::{TileCoord, TileRect};

/// A chord between two reflex corners: on line `at`, from `from` to `to` (lattice units,
/// `from < to`).
#[derive(Clone, Copy, Debug)]
struct Chord {
    at: usize,
    from: usize,
    to: usize,
}

/// Cell occupancy of a region, with lattice-corner helpers.
struct Mask {
    w: usize,
    h: usize,
    cells: Vec<bool>,
}

impl Mask {
    fn cell(&self, x: isize, y: isize) -> bool {
        x >= 0
            && y >= 0
            && (x as usize) < self.w
            && (y as usize) < self.h
            && self.cells[y as usize * self.w + x as usize]
    }

    /// The four cells around lattice point `(i, j)`: NW, NE, SW, SE.
    fn around(&self, i: usize, j: usize) -> [bool; 4] {
        let (i, j) = (i as isize, j as isize);
        [
            self.cell(i - 1, j - 1),
            self.cell(i, j - 1),
            self.cell(i - 1, j),
            self.cell(i, j),
        ]
    }

    /// For a reflex point (three of four cells solid): the horizontal direction (+1 east, -1
    /// west) and vertical direction (+1 south, -1 north) its cuts run into the solid.
    fn reflex(&self, i: usize, j: usize) -> Option<(isize, isize)> {
        let a = self.around(i, j);
        if a.iter().filter(|&&s| s).count() != 3 {
            return None;
        }
        let empty = a.iter().position(|&s| !s)?;
        // The empty quadrant's x side (west for NW/SW) and y side (north for NW/NE).
        let (ex, ey) = match empty {
            0 => (-1, -1),
            1 => (1, -1),
            2 => (-1, 1),
            _ => (1, 1),
        };
        Some((-ex, -ey))
    }

    /// Whether the horizontal unit segment on line `j` from `x` to `x + 1` has solid cells on
    /// both sides.
    fn h_interior(&self, x: usize, j: usize) -> bool {
        let (x, j) = (x as isize, j as isize);
        self.cell(x, j - 1) && self.cell(x, j)
    }

    /// Whether the vertical unit segment on line `i` from `y` to `y + 1` is interior.
    fn v_interior(&self, i: usize, y: usize) -> bool {
        let (i, y) = (i as isize, y as isize);
        self.cell(i - 1, y) && self.cell(i, y)
    }
}

/// Partition the cells of `region` for which `solid` holds into the fewest rectangles,
/// appending them to `out` (in row-major order of their top-left cells).
///
/// Costs memory and time in proportion to the region's area (about 40 bytes a cell, plus the
/// chords between reflex corners), so call it on chunk-sized regions;
/// [`build_geometry`](crate::build_geometry) and the collision cache merge chunk by chunk.
pub fn merge_rectangles(
    region: TileRect,
    mut solid: impl FnMut(TileCoord) -> bool,
    out: &mut Vec<TileRect>,
) {
    let (w, h) = (region.width() as usize, region.height() as usize);
    if w == 0 || h == 0 {
        return;
    }
    let mut cells = vec![false; w * h];
    let mut any = false;
    for (i, c) in region.cells().enumerate() {
        let s = solid(c);
        cells[i] = s;
        any |= s;
    }
    if !any {
        return;
    }
    let mask = Mask { w, h, cells };
    let first = out.len();
    partition(&mask, |x0, y0, x1, y1| {
        out.push(TileRect::new(
            TileCoord::new(region.min.x + x0 as i32, region.min.y + y0 as i32),
            TileCoord::new(region.min.x + x1 as i32, region.min.y + y1 as i32),
        ));
    });
    out[first..].sort_unstable_by_key(|r| r.min);
}

// One pass per stage of the method (corners, chords, matching, cuts, pieces); splitting it would
// only pass the same half-dozen buffers between functions.
#[allow(clippy::too_many_lines)]
fn partition(mask: &Mask, mut emit: impl FnMut(usize, usize, usize, usize)) {
    let (w, h) = (mask.w, mask.h);
    // Reflex corners and their cut directions, by lattice point.
    let mut reflex = vec![None; (w + 1) * (h + 1)];
    for j in 0..=h {
        for i in 0..=w {
            reflex[j * (w + 1) + i] = mask.reflex(i, j);
        }
    }
    let is_reflex = |i: usize, j: usize| reflex[j * (w + 1) + i].is_some();

    // Chords: walk from each reflex corner along its cut direction (east or south only, so each
    // chord is found once from its western or northern end) over interior segments; a chord
    // exists when the walk reaches another reflex corner.
    let mut horizontal = Vec::new();
    let mut vertical = Vec::new();
    for j in 0..=h {
        for i in 0..=w {
            let Some((dx, dy)) = reflex[j * (w + 1) + i] else {
                continue;
            };
            if dx > 0 {
                let mut x = i;
                while x < w && mask.h_interior(x, j) {
                    x += 1;
                    if is_reflex(x, j) {
                        horizontal.push(Chord {
                            at: j,
                            from: i,
                            to: x,
                        });
                        break;
                    }
                }
            }
            if dy > 0 {
                let mut y = j;
                while y < h && mask.v_interior(i, y) {
                    y += 1;
                    if is_reflex(i, y) {
                        vertical.push(Chord {
                            at: i,
                            from: j,
                            to: y,
                        });
                        break;
                    }
                }
            }
        }
    }

    // Bipartite crossing graph and a maximum matching (augmenting paths, iterative).
    let crosses = |hc: &Chord, vc: &Chord| {
        vc.at >= hc.from && vc.at <= hc.to && hc.at >= vc.from && hc.at <= vc.to
    };
    let adjacency: Vec<Vec<usize>> = horizontal
        .iter()
        .map(|hc| {
            vertical
                .iter()
                .enumerate()
                .filter(|(_, vc)| crosses(hc, vc))
                .map(|(k, _)| k)
                .collect()
        })
        .collect();
    let mut match_h: Vec<Option<usize>> = vec![None; horizontal.len()];
    let mut match_v: Vec<Option<usize>> = vec![None; vertical.len()];
    let mut search = Search {
        seen: vec![0; vertical.len()],
        round: 0,
        path: Vec::new(),
        via: Vec::new(),
    };
    for start in 0..horizontal.len() {
        augment(start, &adjacency, &mut match_h, &mut match_v, &mut search);
    }
    // König: from every unmatched horizontal chord, alternate along free edges to vertical
    // chords and back along matched ones. Reached horizontals and unreached verticals form a
    // maximum independent set.
    let mut reach_h = vec![false; horizontal.len()];
    let mut reach_v = vec![false; vertical.len()];
    let mut stack: Vec<usize> = (0..horizontal.len())
        .filter(|&k| match_h[k].is_none())
        .collect();
    for &k in &stack {
        reach_h[k] = true;
    }
    while let Some(k) = stack.pop() {
        for &v in &adjacency[k] {
            if !reach_v[v] {
                reach_v[v] = true;
                if let Some(back) = match_v[v]
                    && !reach_h[back]
                {
                    reach_h[back] = true;
                    stack.push(back);
                }
            }
        }
    }

    // Cuts: hcut[j * w + x] is the horizontal unit segment on line j from x; vcut[i * h + y]
    // the vertical one on line i from y.
    let mut hcut = vec![false; (h + 1) * w];
    let mut vcut = vec![false; (w + 1) * h];
    let mut resolved = vec![false; (w + 1) * (h + 1)];
    for (k, c) in horizontal.iter().enumerate() {
        if reach_h[k] {
            for x in c.from..c.to {
                hcut[c.at * w + x] = true;
            }
            resolved[c.at * (w + 1) + c.from] = true;
            resolved[c.at * (w + 1) + c.to] = true;
        }
    }
    for (k, c) in vertical.iter().enumerate() {
        if !reach_v[k] {
            for y in c.from..c.to {
                vcut[c.at * h + y] = true;
            }
            resolved[c.from * (w + 1) + c.at] = true;
            resolved[c.to * (w + 1) + c.at] = true;
        }
    }
    // Every reflex corner left gets one horizontal cut, run until it meets the boundary or
    // another cut.
    for j in 0..=h {
        for i in 0..=w {
            let Some((dx, _)) = reflex[j * (w + 1) + i] else {
                continue;
            };
            if resolved[j * (w + 1) + i] {
                continue;
            }
            resolved[j * (w + 1) + i] = true;
            let mut x = i;
            loop {
                // The segment about to be cut, and the point it leads to.
                let (seg, next) = if dx > 0 {
                    if x >= w {
                        break;
                    }
                    (x, x + 1)
                } else {
                    if x == 0 {
                        break;
                    }
                    (x - 1, x - 1)
                };
                if !mask.h_interior(seg, j) || hcut[j * w + seg] {
                    break;
                }
                hcut[j * w + seg] = true;
                x = next;
                let touches_vertical = (j > 0 && vcut[x * h + j - 1]) || (j < h && vcut[x * h + j]);
                if is_reflex(x, j) {
                    resolved[j * (w + 1) + x] = true;
                    break;
                }
                if touches_vertical {
                    break;
                }
            }
        }
    }

    // The pieces are the connected cell groups the cuts leave; each is a rectangle.
    let mut label = vec![usize::MAX; w * h];
    let mut stack = Vec::new();
    for start in 0..w * h {
        if !mask.cells[start] || label[start] != usize::MAX {
            continue;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
        label[start] = start;
        stack.push(start);
        while let Some(c) = stack.pop() {
            let (x, y) = (c % w, c / w);
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x + 1);
            y1 = y1.max(y + 1);
            let mut visit = |n: usize, open: bool| {
                if open && mask.cells[n] && label[n] == usize::MAX {
                    label[n] = start;
                    stack.push(n);
                }
            };
            if x + 1 < w {
                visit(c + 1, !vcut[(x + 1) * h + y]);
            }
            if x > 0 {
                visit(c - 1, !vcut[x * h + y]);
            }
            if y + 1 < h {
                visit(c + w, !hcut[(y + 1) * w + x]);
            }
            if y > 0 {
                visit(c - w, !hcut[y * w + x]);
            }
        }
        emit(x0, y0, x1, y1);
    }
}

/// Find an augmenting path from horizontal chord `start`; on success flip it.
/// Buffers one matching reuses across its augmenting searches: a search stamps the vertical
/// chords it sees with its own number instead of clearing a flag array each time.
struct Search {
    seen: Vec<usize>,
    round: usize,
    path: Vec<(usize, usize)>,
    via: Vec<usize>,
}

fn augment(
    start: usize,
    adjacency: &[Vec<usize>],
    match_h: &mut [Option<usize>],
    match_v: &mut [Option<usize>],
    search: &mut Search,
) -> bool {
    // Depth-first search with an explicit stack of (horizontal, next edge index).
    search.round += 1;
    let round = search.round;
    let Search {
        seen, path, via, ..
    } = search;
    path.clear();
    path.push((start, 0));
    // via[k] = the vertical chord through which the k-th horizontal on the path was reached.
    via.clear();
    while let Some(top) = path.last_mut() {
        let hk = top.0;
        if let Some(&v) = adjacency[hk].get(top.1) {
            top.1 += 1;
            if seen[v] == round {
                continue;
            }
            seen[v] = round;
            match match_v[v] {
                None => {
                    // Flip the path: each horizontal takes the vertical after it.
                    via.push(v);
                    for (k, &(hk, _)) in path.iter().enumerate() {
                        let v = via[k];
                        match_h[hk] = Some(v);
                        match_v[v] = Some(hk);
                    }
                    return true;
                }
                Some(next) => {
                    via.push(v);
                    path.push((next, 0));
                }
            }
        } else {
            path.pop();
            via.pop();
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rects_of(rows: &[&str]) -> Vec<TileRect> {
        let h = rows.len() as u32;
        let w = rows[0].len() as u32;
        let region = TileRect::from_size(TileCoord::new(0, 0), w, h);
        let mut out = Vec::new();
        merge_rectangles(
            region,
            |c| rows[c.y as usize].as_bytes()[c.x as usize] == b'#',
            &mut out,
        );
        // The rectangles tile the solid cells exactly once.
        let mut covered = vec![0u32; (w * h) as usize];
        for r in &out {
            for c in r.cells() {
                assert_eq!(rows[c.y as usize].as_bytes()[c.x as usize], b'#', "{r:?}");
                covered[(c.y as u32 * w + c.x as u32) as usize] += 1;
            }
        }
        for (i, n) in covered.iter().enumerate() {
            let solid = rows[i / w as usize].as_bytes()[i % w as usize] == b'#';
            assert_eq!(*n, u32::from(solid), "cell {i}");
        }
        out
    }

    #[test]
    fn known_shapes_take_the_fewest_rectangles() {
        assert_eq!(rects_of(&["###", "###"]).len(), 1);
        // An L: two rectangles.
        assert_eq!(rects_of(&["#..", "#..", "###"]).len(), 2);
        // A plus: three.
        assert_eq!(rects_of(&[".#.", "###", ".#."]).len(), 3);
        // A ring around a hole: four.
        assert_eq!(rects_of(&["###", "#.#", "###"]).len(), 4);
        // A notch in the top row: two reflex corners whose cuts point apart, so no chord and
        // 2 - 0 + 1 = 3 rectangles.
        assert_eq!(rects_of(&["##.##", "#####", "#####"]).len(), 3);
        // Two blocks overlapping by one row: the two reflex corners face each other across one
        // cell edge, and that chord gives 2 - 1 + 1 = 2 rectangles where separate cuts give 3.
        assert_eq!(rects_of(&["##..", "##..", "####", "..##", "..##"]).len(), 2);
        // A staircase of four steps: four rectangles.
        assert_eq!(rects_of(&["#...", "##..", "###.", "####"]).len(), 4);
        // Diagonal touching cells stay separate.
        assert_eq!(rects_of(&["#.", ".#"]).len(), 2);
        // A thick plus where chords compete: four reflex corners, two horizontal and two
        // vertical chords each crossing both of the other kind. Two non-crossing chords at most,
        // so 4 - 2 + 1 = 3 rectangles.
        assert_eq!(rects_of(&[".##.", "####", "####", ".##."]).len(), 3);
        // Teeth above and below a bar: eight reflex corners, four vertical chords that cross
        // nothing, so 8 - 4 + 1 = 5 rectangles (three columns and two bar pieces).
        assert_eq!(rects_of(&["#.#.#", "#####", "#.#.#"]).len(), 5);
    }
}
