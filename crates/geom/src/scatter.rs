//! Seeded point sets for placing props: Poisson-disc and jittered-grid
//! patterns over a rectangle or a polygon, and area-uniform and
//! Poisson-disc samples over a mesh's surface.
//!
//! Every function is a pure function of its arguments: the same seed
//! gives the same points, in the same order, on every run.

use std::collections::HashMap;

use renew_math::{Vec2, Vec3};
use renew_mesh::MeshData;

use crate::util::{REACH, SplitMix, TAU, clamp, corners, triangle_cross, unit_or, v3};
use crate::{GeomError, MAX_SAMPLES};

/// Candidates tried around each point before it is retired.
const ATTEMPTS: u32 = 30;

/// Refuses a request that amounts to more than [`MAX_SAMPLES`] points.
fn within_limit(asked: f64) -> Result<(), GeomError> {
    if asked <= MAX_SAMPLES as f64 {
        Ok(())
    } else {
        Err(too_many(asked))
    }
}

/// The refusal of a request that amounts to about `asked` points (at
/// least one more than [`MAX_SAMPLES`]).
fn too_many(asked: f64) -> GeomError {
    GeomError::TooLarge {
        // The cast saturates.
        asked: (asked as u64).max(MAX_SAMPLES as u64 + 1),
        limit: MAX_SAMPLES as u64,
    }
}

/// Whether a rectangle is one: corners that are usable numbers, the
/// second not below or left of the first.
fn is_region(min: Vec2, max: Vec2) -> bool {
    let fits = |v: Vec2| v.x.abs() <= REACH && v.y.abs() <= REACH;
    fits(min) && fits(max) && max.x >= min.x && max.y >= min.y
}

/// Points in the rectangle from `min` to `max`, no two closer than
/// `radius`, packed about as densely as that allows (blue noise): grown
/// outward from a random first point by trying thirty candidates in
/// the ring between one and two radii around each accepted point.
///
/// A radius that is not a positive number, or a rectangle that is inside
/// out or not finite, has no points: the result is empty.
///
/// # Errors
///
/// [`GeomError::TooLarge`] when the rectangle is so large beside the
/// radius that it would hold more than [`MAX_SAMPLES`] points — a
/// different answer from an empty set, which means there was no room.
/// The request is judged from its area up front, and a pattern that
/// still grows past the limit stops there with this error: no more than
/// [`MAX_SAMPLES`] points are ever returned.
pub fn poisson_disc(min: Vec2, max: Vec2, radius: f32, seed: u64) -> Result<Vec<Vec2>, GeomError> {
    if !(radius > 0.0 && radius.is_finite() && is_region(min, max)) {
        return Ok(Vec::new());
    }
    let size = max - min;
    let cell = radius / core::f32::consts::SQRT_2;
    // Blue noise at this spacing settles at about 0.6 to 0.7 points for
    // each square of the radius: refuse up front what would surely be
    // too many, and stop below the limit (see the loop) whatever the
    // pattern turns out to hold.
    let squares = f64::from(size.x / radius + 1.0) * f64::from(size.y / radius + 1.0);
    within_limit(squares * 0.7)?;
    let columns = (size.x / cell).floor() as usize + 1;
    let rows = (size.y / cell).floor() as usize + 1;
    let mut grid = vec![u32::MAX; columns * rows];
    let mut points: Vec<Vec2> = Vec::new();
    let mut active: Vec<u32> = Vec::new();
    let mut rng = SplitMix(seed);
    let cell_of = |p: Vec2| -> (usize, usize) {
        (
            (((p.x - min.x) / cell) as usize).min(columns - 1),
            (((p.y - min.y) / cell) as usize).min(rows - 1),
        )
    };
    let first = Vec2::new(min.x + rng.unit() * size.x, min.y + rng.unit() * size.y);
    let (cx, cy) = cell_of(first);
    grid[cy * columns + cx] = 0;
    points.push(first);
    active.push(0);
    while !active.is_empty() {
        let pick = ((rng.unit() * active.len() as f32) as usize).min(active.len() - 1);
        let centre = points[active[pick] as usize];
        let mut placed = false;
        for _ in 0..ATTEMPTS {
            let angle = TAU * rng.unit();
            // Uniform over the ring's area.
            let reach = radius * (1.0 + 3.0 * rng.unit()).sqrt();
            let candidate = centre + Vec2::new(angle.cos(), angle.sin()) * reach;
            if candidate.x < min.x
                || candidate.y < min.y
                || candidate.x > max.x
                || candidate.y > max.y
            {
                continue;
            }
            let (cx, cy) = cell_of(candidate);
            let mut free = true;
            'near: for ny in cy.saturating_sub(2)..(cy + 3).min(rows) {
                for nx in cx.saturating_sub(2)..(cx + 3).min(columns) {
                    let other = grid[ny * columns + nx];
                    if other != u32::MAX
                        && (points[other as usize] - candidate).length_squared() < radius * radius
                    {
                        free = false;
                        break 'near;
                    }
                }
            }
            if free {
                if points.len() >= MAX_SAMPLES {
                    return Err(too_many(squares * 0.7));
                }
                grid[cy * columns + cx] = points.len() as u32;
                active.push(points.len() as u32);
                points.push(candidate);
                placed = true;
                break;
            }
        }
        if !placed {
            active.swap_remove(pick);
        }
    }
    Ok(points)
}

/// Whether `point` lies inside the polygon `outline` (even-odd rule).
#[must_use]
pub fn point_in_polygon(point: Vec2, outline: &[Vec2]) -> bool {
    let mut inside = false;
    let n = outline.len();
    for i in 0..n {
        let (a, b) = (outline[i], outline[(i + 1) % n]);
        if (a.y > point.y) != (b.y > point.y)
            && point.x < a.x + (point.y - a.y) / (b.y - a.y) * (b.x - a.x)
        {
            inside = !inside;
        }
    }
    inside
}

/// [`poisson_disc`] over a polygonal region: points inside `outline` and
/// outside every one of `holes`, no two closer than `radius`.
///
/// # Errors
///
/// [`GeomError::TooLarge`], as [`poisson_disc`] over the outline's bounds.
pub fn poisson_disc_in(
    outline: &[Vec2],
    holes: &[Vec<Vec2>],
    radius: f32,
    seed: u64,
) -> Result<Vec<Vec2>, GeomError> {
    let Some(&first) = outline.first() else {
        return Ok(Vec::new());
    };
    let (mut min, mut max) = (first, first);
    for &p in outline {
        min = min.min(p);
        max = max.max(p);
    }
    let mut points = poisson_disc(min, max, radius, seed)?;
    points.retain(|&p| {
        point_in_polygon(p, outline) && !holes.iter().any(|hole| point_in_polygon(p, hole))
    });
    Ok(points)
}

/// One point per `cell × cell` square of the rectangle from `min` to
/// `max`, each moved from its square's centre by up to `jitter` (`0`:
/// a perfect grid, `1`: anywhere in its square) of half a cell. Cheaper
/// and more even than Poisson-disc, with a visible grid at low jitter.
///
/// The squares are stretched slightly so a whole number fits each way.
/// A cell that is not a positive number, or a rectangle that is inside
/// out or not finite, has no points; a jitter that is NaN counts as
/// zero.
///
/// # Errors
///
/// [`GeomError::TooLarge`] for more than [`MAX_SAMPLES`] squares.
pub fn jittered_grid(
    min: Vec2,
    max: Vec2,
    cell: f32,
    jitter: f32,
    seed: u64,
) -> Result<Vec<Vec2>, GeomError> {
    if !(cell > 0.0 && cell.is_finite() && is_region(min, max)) {
        return Ok(Vec::new());
    }
    let size = max - min;
    within_limit(f64::from((size.x / cell).max(1.0)) * f64::from((size.y / cell).max(1.0)))?;
    let columns = ((size.x / cell).floor() as usize).max(1);
    let rows = ((size.y / cell).floor() as usize).max(1);
    let jitter = clamp(jitter, 0.0, 1.0);
    let mut rng = SplitMix(seed);
    let mut points = Vec::with_capacity(columns * rows);
    let step = Vec2::new(size.x / columns as f32, size.y / rows as f32);
    for row in 0..rows {
        for column in 0..columns {
            let offset = Vec2::new(rng.unit() - 0.5, rng.unit() - 0.5) * jitter;
            points.push(Vec2::new(
                min.x + (column as f32 + 0.5 + offset.x) * step.x,
                min.y + (row as f32 + 0.5 + offset.y) * step.y,
            ));
        }
    }
    Ok(points)
}

/// A point on a mesh's surface.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfacePoint {
    /// Where.
    pub position: Vec3,
    /// The surface's unit normal there: the mesh's shading normals
    /// interpolated when it has them, the triangle's own otherwise.
    pub normal: Vec3,
    /// The triangle the point lies on.
    pub triangle: u32,
    /// Weights of the triangle's corners at the point.
    pub barycentric: [f32; 3],
}

/// Cumulative triangle areas, for picking triangles in proportion to
/// their size. The caller has checked the index list.
fn area_table(mesh: &MeshData) -> Vec<f32> {
    let mut total = 0.0;
    (0..mesh.indices.len() / 3)
        .map(|t| {
            let [a, b, c] = corners(&mesh.positions, &mesh.indices, t);
            let area = 0.5 * triangle_cross(a, b, c).length();
            if area.is_finite() {
                total += area;
            }
            total
        })
        .collect()
}

/// A uniformly random point of the surface.
fn pick(mesh: &MeshData, table: &[f32], rng: &mut SplitMix) -> SurfacePoint {
    let total = table[table.len() - 1];
    let target = rng.unit() * total;
    let t = table
        .partition_point(|&sum| sum <= target)
        .min(table.len() - 1);
    let (r1, r2) = (rng.unit().sqrt(), rng.unit());
    let w = [1.0 - r1, r1 * (1.0 - r2), r1 * r2];
    let p = corners(&mesh.positions, &mesh.indices, t);
    let face = triangle_cross(p[0], p[1], p[2]);
    let normal = if mesh.normals.len() == mesh.positions.len() {
        let n = |k: usize| v3(mesh.normals[mesh.indices[t * 3 + k] as usize]);
        unit_or(
            n(0) * w[0] + n(1) * w[1] + n(2) * w[2],
            unit_or(face, Vec3::Y),
        )
    } else {
        unit_or(face, Vec3::Y)
    };
    SurfacePoint {
        position: p[0] * w[0] + p[1] * w[1] + p[2] * w[2],
        normal,
        triangle: t as u32,
        barycentric: w,
    }
}

/// `count` independent random points on the mesh's surface (at most
/// [`MAX_SAMPLES`]), uniform by area: a triangle twice as large gets
/// twice as many. Empty for a mesh without area.
#[must_use]
pub fn on_mesh(mesh: &MeshData, count: u32, seed: u64) -> Vec<SurfacePoint> {
    if !crate::ops::indices_valid(mesh) {
        return Vec::new();
    }
    let table = area_table(mesh);
    if !table.last().is_some_and(|&total| total > 0.0) {
        return Vec::new();
    }
    let mut rng = SplitMix(seed);
    (0..count.min(MAX_SAMPLES as u32))
        .map(|_| pick(mesh, &table, &mut rng))
        .collect()
}

/// Points on the mesh's surface no two of which are closer than `radius`
/// (straight-line distance), by dart throwing: area-uniform candidates
/// are drawn and kept when nothing kept so far is within the radius.
/// The result is close to as dense as the spacing allows, though not
/// guaranteed to fill every last gap.
///
/// A radius that is not a positive number, or a mesh without area, has
/// no points.
///
/// # Errors
///
/// [`GeomError::TooLarge`] when the surface is so large beside the
/// radius that it would hold more than [`MAX_SAMPLES`] points.
pub fn poisson_on_mesh(
    mesh: &MeshData,
    radius: f32,
    seed: u64,
) -> Result<Vec<SurfacePoint>, GeomError> {
    if !crate::ops::indices_valid(mesh) {
        return Ok(Vec::new());
    }
    let table = area_table(mesh);
    let total = table.last().copied().unwrap_or(0.0);
    if !(radius > 0.0 && radius.is_finite() && total > 0.0) {
        return Ok(Vec::new());
    }
    let squares = f64::from(total) / (f64::from(radius) * f64::from(radius));
    within_limit(squares * 0.7)?;
    // A dozen darts for every place a point could go.
    let candidates = ((squares * 12.0).ceil() as u32).max(16);
    let mut rng = SplitMix(seed);
    let mut kept: Vec<SurfacePoint> = Vec::new();
    let mut cells: HashMap<[i64; 3], Vec<u32>> = HashMap::new();
    let cell_of = |p: Vec3| -> [i64; 3] {
        // The casts saturate, and a NaN lands in cell zero.
        [
            (p.x / radius).floor() as i64,
            (p.y / radius).floor() as i64,
            (p.z / radius).floor() as i64,
        ]
    };
    for _ in 0..candidates {
        let candidate = pick(mesh, &table, &mut rng);
        let cell = cell_of(candidate.position);
        let mut free = true;
        'near: for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let near = [
                        cell[0].saturating_add(dx),
                        cell[1].saturating_add(dy),
                        cell[2].saturating_add(dz),
                    ];
                    let Some(list) = cells.get(&near) else {
                        continue;
                    };
                    for &other in list {
                        if (kept[other as usize].position - candidate.position).length_squared()
                            < radius * radius
                        {
                            free = false;
                            break 'near;
                        }
                    }
                }
            }
        }
        if free {
            if kept.len() >= MAX_SAMPLES {
                return Err(too_many(squares * 0.7));
            }
            cells.entry(cell).or_default().push(kept.len() as u32);
            kept.push(candidate);
        }
    }
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::primitives;

    #[test]
    fn poisson_points_keep_their_distance_and_fill_the_region() {
        let (min, max) = (Vec2::new(-5.0, 2.0), Vec2::new(15.0, 12.0));
        let radius = 0.8;
        let points = poisson_disc(min, max, radius, 42).unwrap();
        assert_eq!(
            points,
            poisson_disc(min, max, radius, 42).unwrap(),
            "same seed, same points"
        );
        assert_ne!(points, poisson_disc(min, max, radius, 43).unwrap());
        for (i, &a) in points.iter().enumerate() {
            assert!(a.x >= min.x && a.x <= max.x && a.y >= min.y && a.y <= max.y);
            for &b in &points[i + 1..] {
                assert!((a - b).length() >= radius * 0.9999);
            }
        }
        // Blue noise at this spacing lands between about 0.6 and 0.9
        // points per radius squared.
        let density = points.len() as f32 * radius * radius / 200.0;
        assert!(density > 0.55 && density < 0.95, "density {density}");
        // Maximal: no room left for another point on a fine probe grid.
        for iy in 0..50 {
            for ix in 0..100 {
                let probe = Vec2::new(min.x + 0.2 * ix as f32, min.y + 0.2 * iy as f32);
                let nearest = points
                    .iter()
                    .map(|&p| (p - probe).length())
                    .fold(f32::MAX, f32::min);
                assert!(nearest < 2.0 * radius, "a gap of {nearest} at {probe:?}");
            }
        }
    }

    #[test]
    fn regions_grids_and_surfaces_are_respected() {
        let triangle = [
            Vec2::new(0.0, 0.0),
            Vec2::new(10.0, 0.0),
            Vec2::new(0.0, 10.0),
        ];
        let inside = poisson_disc_in(&triangle, &[], 0.5, 1).unwrap();
        assert!(inside.len() > 50);
        assert!(
            inside
                .iter()
                .all(|p| p.x >= 0.0 && p.y >= 0.0 && p.x + p.y <= 10.0)
        );
        // Requests no machine could serve are refused by name, which is
        // not the same answer as a region with no room.
        let vast = Vec2::new(1.0e6, 1.0e6);
        assert!(matches!(
            poisson_disc(Vec2::ZERO, vast, 0.01, 1),
            Err(GeomError::TooLarge { .. })
        ));
        assert!(matches!(
            jittered_grid(Vec2::ZERO, vast, 0.01, 0.5, 1),
            Err(GeomError::TooLarge { .. })
        ));
        assert!(matches!(
            poisson_on_mesh(&primitives::cuboid(Vec3::new(1.0, 1.0, 1.0)), 1.0e-6, 3),
            Err(GeomError::TooLarge { .. })
        ));
        assert_eq!(
            poisson_disc(Vec2::ZERO, Vec2::new(-1.0, 1.0), 0.1, 1),
            Ok(Vec::new())
        );
        // Numbers that are no numbers give no points, and no panic.
        for x in [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.0,
            -1.0,
            1.0e30,
            1.0e-40,
        ] {
            for y in [f32::NAN, f32::INFINITY, -1.0, 0.0, 1.0e30] {
                let _ = poisson_disc(Vec2::new(x, 0.0), Vec2::new(1.0, y), y, 1);
                let _ = poisson_disc(Vec2::ZERO, Vec2::new(4.0, 4.0), x, 1);
                let _ = poisson_disc_in(
                    &[Vec2::ZERO, Vec2::new(x, 1.0), Vec2::new(1.0, y)],
                    &[],
                    0.5,
                    1,
                );
                let _ = jittered_grid(Vec2::new(x, y), Vec2::new(y, x), x, y, 1);
                let _ = jittered_grid(Vec2::ZERO, Vec2::new(4.0, 4.0), 1.0, x, 1);
                let _ = point_in_polygon(
                    Vec2::new(x, y),
                    &[Vec2::ZERO, Vec2::new(x, 1.0), Vec2::new(1.0, y)],
                );
            }
        }
        let jittered = jittered_grid(Vec2::ZERO, Vec2::new(4.0, 4.0), 1.0, f32::NAN, 1).unwrap();
        assert!(jittered.iter().all(|p| p.x.is_finite() && p.y.is_finite()));

        let grid = jittered_grid(Vec2::ZERO, Vec2::new(8.0, 4.0), 1.0, 0.5, 5).unwrap();
        assert_eq!(grid.len(), 32);
        for (k, p) in grid.iter().enumerate() {
            let (column, row) = ((k % 8) as f32, (k / 8) as f32);
            assert!((p.x - column - 0.5).abs() <= 0.25 && (p.y - row - 0.5).abs() <= 0.25);
        }

        let sphere = primitives::icosphere(2.0, 3);
        let points = on_mesh(&sphere, 4000, 8);
        assert_eq!(points.len(), 4000);
        let mut upper = 0;
        for point in &points {
            assert!((point.position.length() - 2.0).abs() < 0.03);
            assert!(point.normal.dot(point.position) > 1.9);
            upper += u32::from(point.position.y > 0.0);
        }
        // Uniform by area: half the points on each hemisphere.
        assert!(
            (1850..2150).contains(&upper),
            "{upper} of 4000 on the upper half"
        );
        let spaced = poisson_on_mesh(&sphere, 0.5, 8).unwrap();
        assert!(spaced.len() > 100);
        for (i, a) in spaced.iter().enumerate() {
            for b in &spaced[i + 1..] {
                assert!((a.position - b.position).length() >= 0.5);
            }
        }
    }
}
