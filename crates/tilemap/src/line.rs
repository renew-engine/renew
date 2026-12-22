//! Lines of cells: what the line tool paints.

use crate::coord::TileCoord;
use crate::grid::Grid;

/// The cells of a line from `a` to `b` inclusive, appended to `out` in order from `a`.
///
/// On orthogonal and isometric grids this is Bresenham's line in tile space: each step moves to
/// a side or corner neighbour. On hexagonal and staggered grids it is the hexagonal line: the
/// cells nearest to evenly spaced points between the two centres, each a neighbour of the last
/// (ties are broken the same way every time).
pub fn line_cells(grid: &Grid, a: TileCoord, b: TileCoord, out: &mut Vec<TileCoord>) {
    match (grid.axial_any(a), grid.axial_any(b)) {
        (Some(pa), Some(pb)) => hex_line(grid, pa, pb, out),
        _ => bresenham(a, b, out),
    }
}

fn bresenham(a: TileCoord, b: TileCoord, out: &mut Vec<TileCoord>) {
    let (mut x, mut y) = (i64::from(a.x), i64::from(a.y));
    let (x1, y1) = (i64::from(b.x), i64::from(b.y));
    let dx = (x1 - x).abs();
    let dy = -(y1 - y).abs();
    let sx = if x < x1 { 1 } else { -1 };
    let sy = if y < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        // Both coordinates stay between the endpoints, so they fit an i32.
        out.push(TileCoord::new(
            i32::try_from(x).unwrap_or(a.x),
            i32::try_from(y).unwrap_or(a.y),
        ));
        if x == x1 && y == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
}

/// Cube coordinates rounded exactly. The point is `(q, r, s) / den` with `q + r + s == 0`; the
/// caller nudges the three numerators by distinct residues so no rounding ties.
fn cube_round(q: i128, r: i128, s: i128, den: i128) -> [i64; 2] {
    let round = |v: i128| (2 * v + den).div_euclid(2 * den);
    let (mut rq, mut rr, rs) = (round(q), round(r), round(s));
    let dq = (rq * den - q).abs();
    let dr = (rr * den - r).abs();
    let ds = (rs * den - s).abs();
    if dq > dr && dq > ds {
        rq = -rr - rs;
    } else if dr > ds {
        rr = -rq - rs;
    }
    [
        i64::try_from(rq).unwrap_or(0),
        i64::try_from(rr).unwrap_or(0),
    ]
}

fn hex_line(grid: &Grid, a: [i64; 2], b: [i64; 2], out: &mut Vec<TileCoord>) {
    // Scale by 8 and nudge by 1, 2 and -3: the residues modulo 8 of the three distances to the
    // nearest whole numbers are then all different, so neither rounding nor the fix-up ties.
    const M: i128 = 8;
    let dq = b[0] - a[0];
    let dr = b[1] - a[1];
    let n = (dq.unsigned_abs() + dr.unsigned_abs() + (dq + dr).unsigned_abs()) / 2;
    let n = i128::from(n);
    if n == 0 {
        if let Some(c) = grid.cell_of_axial(a) {
            out.push(c);
        }
        return;
    }
    let (aq, ar) = (i128::from(a[0]), i128::from(a[1]));
    let (dq, dr) = (i128::from(dq), i128::from(dr));
    for i in 0..=n {
        let q = (aq * n + dq * i) * M + 1;
        let r = (ar * n + dr * i) * M + 2;
        let s = -q - r;
        let c = cube_round(q, r, s, n * M);
        if let Some(cell) = grid.cell_of_axial(c) {
            out.push(cell);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::{HexLayout, HexOrientation, StaggerIndex};

    #[test]
    fn bresenham_steps_one_cell_at_a_time() {
        let g = Grid::orthogonal(16, 16).expect("grid");
        let mut out = Vec::new();
        line_cells(&g, TileCoord::new(0, 0), TileCoord::new(5, 2), &mut out);
        assert_eq!(out.first(), Some(&TileCoord::new(0, 0)));
        assert_eq!(out.last(), Some(&TileCoord::new(5, 2)));
        assert_eq!(out.len(), 6);
        for w in out.windows(2) {
            assert!((w[0].x - w[1].x).abs() <= 1 && (w[0].y - w[1].y).abs() <= 1);
        }
    }

    #[test]
    fn hex_line_walks_neighbours() {
        let g = Grid::hexagonal(
            28,
            32,
            8,
            HexOrientation::PointyTop,
            HexLayout::Offset(StaggerIndex::Odd),
        )
        .expect("grid");
        let (a, b) = (TileCoord::new(-3, 2), TileCoord::new(4, -5));
        let mut out = Vec::new();
        line_cells(&g, a, b, &mut out);
        assert_eq!(out.first(), Some(&a));
        assert_eq!(out.last(), Some(&b));
        assert_eq!(out.len() as u64, g.distance(a, b) + 1);
        for w in out.windows(2) {
            assert_eq!(g.distance(w[0], w[1]), 1, "{out:?}");
        }
    }
}
