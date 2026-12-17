//! Paths: curves sampled into oriented frames and measured by distance.
//!
//! A [`Path`] is what roads, rails, rivers, ropes and camera dollies are
//! built on. It answers "where am I, and which way is forward and up,
//! `d` metres along?" — and the reverse, "how far along is the point
//! nearest to me?". Frames are rotation-minimising (they never spin about
//! the direction of travel unless told to), with authored roll on top
//! for banking.
//!
//! A [`PathBuilder`] strings analytic segments together — straights,
//! turns, hills, loops, helices — each starting in exactly the frame the
//! previous one ended in.

use renew_math::{Aabb3, Mat4, Quat, Vec3, Vec4};

use crate::MAX_SAMPLES;
use crate::curve::{Curve, unit_tangent};
use crate::util::{TAU, clamp, finite_or, perpendicular_up, rotate_about, unit_or, usable};

/// A position on a path with the orientation of something riding it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    /// Where.
    pub position: Vec3,
    /// Unit direction of travel: the rider's forward (`+Z`).
    pub tangent: Vec3,
    /// Unit up of the path's surface: the rider's up (`+Y`).
    pub normal: Vec3,
    /// `tangent × normal`: the rider's right (`-X`).
    pub binormal: Vec3,
}

impl Frame {
    /// A frame at `position` heading along `tangent` with `up` as close
    /// to its normal as being perpendicular to the tangent allows.
    #[must_use]
    pub fn new(position: Vec3, tangent: Vec3, up: Vec3) -> Self {
        let tangent = unit_or(tangent, Vec3::Z);
        let normal = perpendicular_up(tangent, up);
        Self {
            position,
            tangent,
            normal,
            binormal: tangent.cross(normal),
        }
    }

    /// The point `right` metres to the right of the frame and `up`
    /// metres above it.
    #[must_use]
    pub fn point(&self, right: f32, up: f32) -> Vec3 {
        self.position + self.binormal * right + self.normal * up
    }

    /// A point given in the rider's local space (`+Z` forward, `+Y` up,
    /// `-X` right) in the path's space.
    #[must_use]
    pub fn transform_point(&self, local: Vec3) -> Vec3 {
        self.position - self.binormal * local.x + self.normal * local.y + self.tangent * local.z
    }

    /// A direction given in the rider's local space in the path's space.
    #[must_use]
    pub fn transform_vector(&self, local: Vec3) -> Vec3 {
        self.normal * local.y + self.tangent * local.z - self.binormal * local.x
    }

    /// The matrix that places a rider on the frame: local `+Z` along the
    /// tangent, `+Y` along the normal.
    #[must_use]
    pub fn to_mat4(&self) -> Mat4 {
        let left = -self.binormal;
        Mat4::from_cols(
            Vec4::new(left.x, left.y, left.z, 0.0),
            Vec4::new(self.normal.x, self.normal.y, self.normal.z, 0.0),
            Vec4::new(self.tangent.x, self.tangent.y, self.tangent.z, 0.0),
            Vec4::new(self.position.x, self.position.y, self.position.z, 1.0),
        )
    }

    /// The rotation that turns a rider's local axes onto the frame.
    #[must_use]
    pub fn rotation(&self) -> Quat {
        let (x, y, z) = (-self.binormal, self.normal, self.tangent);
        // Rotation matrix (columns x, y, z) to quaternion, choosing the
        // largest of the four candidates for the divisor.
        let trace = x.x + y.y + z.z;
        let q = if trace > 0.0 {
            let s = (trace + 1.0).sqrt() * 2.0;
            Quat::new((y.z - z.y) / s, (z.x - x.z) / s, (x.y - y.x) / s, 0.25 * s)
        } else if x.x > y.y && x.x > z.z {
            let s = (1.0 + x.x - y.y - z.z).sqrt() * 2.0;
            Quat::new(0.25 * s, (y.x + x.y) / s, (z.x + x.z) / s, (y.z - z.y) / s)
        } else if y.y > z.z {
            let s = (1.0 + y.y - x.x - z.z).sqrt() * 2.0;
            Quat::new((y.x + x.y) / s, 0.25 * s, (z.y + y.z) / s, (z.x - x.z) / s)
        } else {
            let s = (1.0 + z.z - x.x - y.y).sqrt() * 2.0;
            Quat::new((z.x + x.z) / s, (z.y + y.z) / s, 0.25 * s, (x.y - y.x) / s)
        };
        if q.length_squared() > 0.0 {
            q.normalize()
        } else {
            Quat::IDENTITY
        }
    }

    /// The frame rolled by `angle` radians about its tangent. Positive
    /// angles are clockwise seen from behind: the up leans to the right.
    #[must_use]
    pub fn rolled(&self, angle: f32) -> Self {
        let normal = rotate_about(self.normal, self.tangent, angle);
        Self {
            normal,
            binormal: self.tangent.cross(normal),
            ..*self
        }
    }

    fn blend(&self, other: &Self, u: f32) -> Self {
        let tangent = unit_or(self.tangent.lerp(other.tangent, u), self.tangent);
        let normal = perpendicular_up(tangent, self.normal.lerp(other.normal, u));
        Self {
            position: self.position.lerp(other.position, u),
            tangent,
            normal,
            binormal: tangent.cross(normal),
        }
    }
}

/// The nearest place on a path to some point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PathHit {
    /// Distance along the path of the nearest place, in metres.
    pub distance_along: f32,
    /// The nearest place itself (the same point as `frame.position`).
    pub position: Vec3,
    /// The path's frame there.
    pub frame: Frame,
    /// Straight-line distance from the query point to the path.
    pub distance: f32,
    /// How far the query point is to the right of the frame (negative:
    /// left).
    pub right: f32,
    /// How far the query point is above the frame (negative: below).
    pub up: f32,
}

/// Segments per bounding box in the closest-point index.
const RUN: usize = 8;

/// A curve sampled into frames, measured by distance along it.
///
/// A path holds only points it can measure between: a point with a
/// coordinate that is NaN, infinite or beyond 1e15 is left out wherever
/// it comes from, so a path's length is always a finite number and every
/// query answers for any argument (a distance that is NaN counts as
/// zero).
///
/// A closed path stores its first point again at the end, so the last
/// distance is the whole loop's length. Between samples positions are
/// interpolated linearly and directions by normalised blending, so the
/// distance is exact for the polyline the samples form.
#[derive(Clone, Debug, PartialEq)]
pub struct Path {
    frames: Vec<Frame>,
    distances: Vec<f32>,
    closed: bool,
    /// Bounding boxes over runs of [`RUN`] segments.
    boxes: Vec<(Vec3, Vec3)>,
}

/// One step of the double-reflection method: the normal of the frame
/// `(tangent, normal)` carried across `step` to a point heading along
/// `next`, with the least rotation about the direction of travel.
fn carried_normal(tangent: Vec3, normal: Vec3, step: Vec3, next: Vec3) -> Vec3 {
    let c1 = step.length_squared();
    let (reflected_normal, reflected_tangent) = if c1 > 0.0 {
        (
            normal - step * (2.0 / c1 * step.dot(normal)),
            tangent - step * (2.0 / c1 * step.dot(tangent)),
        )
    } else {
        (normal, tangent)
    };
    let v2 = next - reflected_tangent;
    let c2 = v2.length_squared();
    if c2 > 1e-12 {
        reflected_normal - v2 * (2.0 / c2 * v2.dot(reflected_normal))
    } else {
        reflected_normal
    }
}

/// Smooth interpolation weight: zero slope at both ends.
fn smooth(u: f32) -> f32 {
    let u = u.clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

impl Path {
    /// A path through frames authored elsewhere, kept as they are apart
    /// from being made orthonormal. Consecutive frames at the same
    /// position are merged. `closed` joins the last frame back to the
    /// first.
    #[must_use]
    pub fn from_frames(frames: &[Frame], closed: bool) -> Self {
        let mut kept: Vec<Frame> = Vec::with_capacity(frames.len() + 1);
        for frame in frames {
            if !usable(frame.position) {
                continue;
            }
            let frame = Frame::new(frame.position, frame.tangent, frame.normal);
            if kept
                .last()
                .is_none_or(|last| (last.position - frame.position).length_squared() > 0.0)
            {
                kept.push(frame);
            }
        }
        if closed && kept.len() > 1 {
            // An end that all but meets the start is the start; anything
            // farther off is joined to it by a straight piece.
            let first = kept[0];
            let travelled: f32 = kept
                .windows(2)
                .map(|pair| (pair[1].position - pair[0].position).length())
                .sum();
            let gap = kept
                .last()
                .map_or(0.0, |last| (last.position - first.position).length());
            if gap > 1e-5 * travelled {
                kept.push(first);
            } else {
                kept.pop();
                kept.push(first);
            }
        }
        let mut distances = Vec::with_capacity(kept.len());
        let mut total = 0.0;
        for (i, frame) in kept.iter().enumerate() {
            if i > 0 {
                total += (frame.position - kept[i - 1].position).length();
            }
            distances.push(total);
        }
        let mut path = Self {
            frames: kept,
            distances,
            closed: false,
            boxes: Vec::new(),
        };
        path.closed = closed && path.frames.len() > 2;
        path.rebuild_boxes();
        path
    }

    /// `distance` as a place on this path: wrapped into the circuit of a
    /// closed path, held between the ends of an open one, and zero when
    /// it is NaN.
    fn place(&self, distance: f32) -> f32 {
        let length = self.length();
        if self.closed && length > 0.0 {
            let wrapped = distance.rem_euclid(length);
            // Rounding can bring a tiny negative distance round to the
            // full length; an infinite one has no remainder at all.
            if wrapped >= 0.0 && wrapped < length {
                wrapped
            } else {
                0.0
            }
        } else {
            clamp(distance, 0.0, length)
        }
    }

    /// Rebuilds the bounding boxes the closest-point search skips by.
    fn rebuild_boxes(&mut self) {
        self.boxes.clear();
        let mut at = 0;
        while at + 1 < self.frames.len() {
            let end = (at + RUN).min(self.frames.len() - 1);
            let (mut low, mut high) = (self.frames[at].position, self.frames[at].position);
            for frame in &self.frames[at..=end] {
                low = low.min(frame.position);
                high = high.max(frame.position);
            }
            self.boxes.push((low, high));
            at = end;
        }
    }

    /// Replaces the path with an open one through `points`, as
    /// [`Path::from_points`] would build it, reusing this path's memory:
    /// once it has held as many points, rebuilding allocates nothing.
    /// For paths that move every frame — ropes, cables, trails. Points
    /// that are not finite (a simulation that has blown up) are skipped.
    pub fn set_points(&mut self, points: &[Vec3], up: Vec3) {
        self.frames.clear();
        self.distances.clear();
        self.closed = false;
        // The points kept are the ones `from_points` keeps: usable, and
        // not repeating the point kept before. Tangents come from the
        // kept neighbours, so a doubled or skipped point changes nothing.
        let kept_after = |from: usize, last: Vec3| {
            (from..points.len())
                .find(|&j| usable(points[j]) && (points[j] - last).length_squared() > 0.0)
        };
        let mut current = points.iter().position(|&p| usable(p));
        let mut previous: Option<Vec3> = None;
        let (mut tangent, mut normal, mut total) = (Vec3::Z, up, 0.0);
        while let Some(i) = current {
            let point = points[i];
            let next = kept_after(i + 1, point);
            let ahead = next.map_or(point, |j| points[j]);
            let heading = unit_or(ahead - previous.unwrap_or(point), Vec3::Z);
            if let Some(last) = previous {
                let step = point - last;
                normal = perpendicular_up(heading, carried_normal(tangent, normal, step, heading));
                total += step.length();
            } else {
                normal = perpendicular_up(heading, up);
            }
            tangent = heading;
            self.frames.push(Frame::new(point, tangent, normal));
            self.distances.push(total);
            previous = Some(point);
            current = next;
        }
        self.rebuild_boxes();
    }

    /// A path through `points` with rotation-minimising frames starting
    /// from `up`. Tangents are taken from the neighbouring points.
    #[must_use]
    pub fn from_points(points: &[Vec3], up: Vec3, closed: bool) -> Self {
        Self::propagate(points, None, up, closed)
    }

    /// A path along `curve`, sampled at `samples` equal steps of its
    /// parameter (at least one, at most [`MAX_SAMPLES`]), with
    /// rotation-minimising frames starting from `up`. Pass `closed` for a
    /// curve that ends where it starts.
    #[must_use]
    pub fn from_curve(curve: &dyn Curve, samples: u32, up: Vec3, closed: bool) -> Self {
        let samples = samples.clamp(1, MAX_SAMPLES as u32);
        let mut points = Vec::with_capacity(samples as usize + 1);
        let mut tangents = Vec::with_capacity(samples as usize + 1);
        for i in 0..=samples {
            let t = i as f32 / samples as f32;
            points.push(curve.position(t));
            tangents.push(unit_tangent(curve, t));
        }
        Self::propagate(&points, Some(&tangents), up, closed)
    }

    /// A path along `curve` sampled just densely enough that no chord
    /// strays from the curve by more than `tolerance` metres (measured at
    /// the middle of each chord), within a bound of sixteen halvings.
    #[must_use]
    pub fn from_curve_adaptive(curve: &dyn Curve, tolerance: f32, up: Vec3, closed: bool) -> Self {
        fn refine(
            curve: &dyn Curve,
            a: f32,
            b: f32,
            tolerance: f32,
            depth: u32,
            out: &mut Vec<f32>,
        ) {
            let mid = f32::midpoint(a, b);
            let (pa, pb, pm) = (curve.position(a), curve.position(b), curve.position(mid));
            let quarter = curve.position(f32::midpoint(a, mid));
            let flat = (pm - pa.lerp(pb, 0.5)).length() <= tolerance
                && (quarter - pa.lerp(pb, 0.25)).length() <= tolerance;
            if depth == 0 || flat {
                out.push(b);
            } else {
                refine(curve, a, mid, tolerance, depth - 1, out);
                refine(curve, mid, b, tolerance, depth - 1, out);
            }
        }
        let tolerance = tolerance.max(1e-5);
        let mut ts = vec![0.0];
        // Eight starting spans, so a closed or S-shaped curve whose
        // midpoint happens to sit on the chord is still explored.
        for i in 0..8 {
            refine(
                curve,
                i as f32 / 8.0,
                (i + 1) as f32 / 8.0,
                tolerance,
                13,
                &mut ts,
            );
        }
        let points: Vec<Vec3> = ts.iter().map(|&t| curve.position(t)).collect();
        let tangents: Vec<Vec3> = ts.iter().map(|&t| unit_tangent(curve, t)).collect();
        Self::propagate(&points, Some(&tangents), up, closed)
    }

    /// Builds frames along points by the double-reflection method, which
    /// carries the normal from sample to sample with the least possible
    /// rotation about the tangent.
    fn propagate(points: &[Vec3], tangents: Option<&[Vec3]>, up: Vec3, closed: bool) -> Self {
        let mut p: Vec<Vec3> = Vec::with_capacity(points.len() + 1);
        let mut given: Vec<Vec3> = Vec::with_capacity(points.len() + 1);
        for (i, &point) in points.iter().enumerate() {
            if usable(point)
                && p.last()
                    .is_none_or(|&last| (last - point).length_squared() > 0.0)
            {
                p.push(point);
                if let Some(tangents) = tangents {
                    given.push(tangents[i]);
                }
            }
        }
        let closed = closed && p.len() > 2;
        if closed {
            if (p[p.len() - 1] - p[0]).length_squared() > 0.0 {
                p.push(p[0]);
                if !given.is_empty() {
                    given.push(given[0]);
                }
            } else if !given.is_empty() {
                let last = given.len() - 1;
                given[last] = given[0];
            }
        }
        let n = p.len();
        if n == 0 {
            return Self::from_frames(&[], false);
        }
        let tangent_at = |i: usize| -> Vec3 {
            if !given.is_empty() {
                return given[i];
            }
            let (before, after) = if closed {
                // The last point repeats the first; step over the repeat.
                (p[(i + n - 2) % (n - 1)], p[(i + 1) % (n - 1)])
            } else {
                (p[i.saturating_sub(1)], p[(i + 1).min(n - 1)])
            };
            unit_or(after - before, Vec3::Z)
        };
        let mut frames = Vec::with_capacity(n);
        let mut tangent = tangent_at(0);
        let mut normal = perpendicular_up(tangent, up);
        frames.push(Frame::new(p[0], tangent, normal));
        for i in 1..n {
            let next_tangent = tangent_at(i);
            normal = perpendicular_up(
                next_tangent,
                carried_normal(tangent, normal, p[i] - p[i - 1], next_tangent),
            );
            tangent = next_tangent;
            frames.push(Frame::new(p[i], tangent, normal));
        }
        let mut path = Self::from_frames(&frames, false);
        path.closed = closed;
        if closed {
            // The frame carried once round generally comes back rolled;
            // spread the correction evenly along the length.
            let (first, last) = (path.frames[0], path.frames[path.frames.len() - 1]);
            let error = first
                .tangent
                .dot(last.normal.cross(first.normal))
                .atan2(last.normal.dot(first.normal));
            // A closed path has distinct points, hence a length.
            let length = path.length().max(f32::MIN_POSITIVE);
            for (frame, &distance) in path.frames.iter_mut().zip(&path.distances) {
                *frame = frame.rolled(error * distance / length);
            }
            let end = path.frames.len() - 1;
            path.frames[end] = Frame {
                position: path.frames[end].position,
                ..path.frames[0]
            };
        }
        path
    }

    /// The path's length in metres (a closed path's full circuit).
    #[must_use]
    pub fn length(&self) -> f32 {
        self.distances.last().copied().unwrap_or(0.0)
    }

    /// Whether the path is a loop.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// How many samples the path holds (a closed path counts its first
    /// point twice).
    #[must_use]
    pub fn point_count(&self) -> usize {
        self.frames.len()
    }

    /// The samples.
    #[must_use]
    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }

    /// The distance along the path of each sample.
    #[must_use]
    pub fn distances(&self) -> &[f32] {
        &self.distances
    }

    /// The frame `distance` metres along. An open path clamps to its
    /// ends; a closed one wraps around.
    #[must_use]
    pub fn sample(&self, distance: f32) -> Frame {
        let Some(&first) = self.frames.first() else {
            return Frame::new(Vec3::ZERO, Vec3::Z, Vec3::Y);
        };
        if self.frames.len() == 1 || !(self.length() > 0.0) {
            return first;
        }
        let d = self.place(distance);
        let upper = self
            .distances
            .partition_point(|&x| x <= d)
            .clamp(1, self.frames.len() - 1);
        let (d0, d1) = (self.distances[upper - 1], self.distances[upper]);
        let u = if d1 > d0 { (d - d0) / (d1 - d0) } else { 0.0 };
        self.frames[upper - 1].blend(&self.frames[upper], u)
    }

    /// The frame at the fraction `u` of the length (`0` start, `1` end).
    #[must_use]
    pub fn sample_normalized(&self, u: f32) -> Frame {
        self.sample(u * self.length())
    }

    /// `count` frames equally spaced by distance: from the start to the
    /// end inclusive on an open path, once around without repeating the
    /// start on a closed one. At most [`MAX_SAMPLES`] frames are
    /// returned.
    #[must_use]
    pub fn sample_even(&self, count: u32) -> Vec<Frame> {
        let count = count.min(MAX_SAMPLES as u32);
        let length = self.length();
        let spans = if self.closed {
            count.max(1)
        } else {
            count.saturating_sub(1).max(1)
        };
        (0..count)
            .map(|i| self.sample(length * i as f32 / spans as f32))
            .collect()
    }

    /// The same path sampled at equal distances of about `spacing`
    /// metres (the spacing is adjusted so a whole number fits, and
    /// widened if it would take more than [`MAX_SAMPLES`] samples). A
    /// spacing that is not a positive number returns the path as it is.
    #[must_use]
    pub fn resample(&self, spacing: f32) -> Self {
        let length = self.length();
        if !(length > 0.0 && spacing > 0.0) {
            return self.clone();
        }
        let spans = ((length / spacing).round() as u32).clamp(1, MAX_SAMPLES as u32);
        let frames: Vec<Frame> = (0..=spans)
            .map(|i| {
                let d = if i == spans {
                    length
                } else {
                    length * i as f32 / spans as f32
                };
                // The end of a closed path is its start, not a wrap to it.
                if self.closed && i == spans {
                    Frame {
                        position: self.frames[self.frames.len() - 1].position,
                        ..self.frames[0]
                    }
                } else {
                    self.sample(d.min(length))
                }
            })
            .collect();
        let mut path = Self::from_frames(&frames, false);
        path.closed = self.closed;
        path
    }

    /// The roll that `keys` — `(distance, radians)` pairs — give at
    /// `distance`: held before the first key and after the last, eased
    /// smoothly between neighbours.
    fn roll_at(keys: &[(f32, f32)], distance: f32) -> f32 {
        let Some(&(first_distance, first_roll)) = keys.first() else {
            return 0.0;
        };
        if distance <= first_distance {
            return first_roll;
        }
        for pair in keys.windows(2) {
            let ((d0, r0), (d1, r1)) = (pair[0], pair[1]);
            if distance <= d1 {
                // Keys at one place are passed over above, so `d1 > d0`.
                let u = (distance - d0) / (d1 - d0).max(f32::MIN_POSITIVE);
                return r0 + (r1 - r0) * smooth(u);
            }
        }
        keys[keys.len() - 1].1
    }

    /// The path with authored banking: every frame is rolled about its
    /// tangent by the angle `keys` — `(distance, radians)` pairs — give
    /// there, easing smoothly between keys. Positive roll leans the up
    /// vector to the right. The roll is applied at the path's samples, so
    /// resample a sparsely sampled path first.
    #[must_use]
    pub fn with_roll(&self, keys: &[(f32, f32)]) -> Self {
        self.with_roll_about(keys, 0.0)
    }

    /// Like [`Path::with_roll`], but the surface pivots about the line
    /// `pivot_right` metres to the right of the centre (negative: left)
    /// instead of about the centre line: that line stays exactly where it
    /// was and the centre swings up or down around it. Pivoting a banked
    /// turn on its inner edge keeps that edge level with the road before
    /// and after.
    ///
    /// Frames keep the tangent of the unbanked path, so cross-sections
    /// stay in the planes they were in; where the bank is changing, the
    /// lifted centre line climbs slightly out of that direction.
    #[must_use]
    pub fn with_roll_about(&self, keys: &[(f32, f32)], pivot_right: f32) -> Self {
        // Keys and a pivot that are not finite numbers are ignored.
        let pivot_right = finite_or(pivot_right, 0.0);
        let mut keys: Vec<(f32, f32)> = keys
            .iter()
            .copied()
            .filter(|key| key.0.is_finite() && key.1.is_finite())
            .collect();
        keys.sort_by(|a, b| a.0.total_cmp(&b.0));
        let frames: Vec<Frame> = self
            .frames
            .iter()
            .zip(&self.distances)
            .map(|(frame, &distance)| {
                let rolled = frame.rolled(Self::roll_at(&keys, distance));
                Frame {
                    position: frame.position + (frame.binormal - rolled.binormal) * pivot_right,
                    ..rolled
                }
            })
            .collect();
        let mut path = Self::from_frames(&frames, false);
        path.closed = self.closed;
        path
    }

    /// The nearest place on the path to `point`. A point that is not
    /// finite is near nothing: the answer is then the path's start, with
    /// a distance that is not finite either.
    #[must_use]
    pub fn closest_point(&self, point: Vec3) -> PathHit {
        self.closest_in(
            point,
            &[(0, self.frames.len().saturating_sub(1), 0.0, f32::INFINITY)],
        )
    }

    /// The nearest place to `point` among the parts of the path within
    /// `window` metres either side of the distance `around`.
    ///
    /// A path that loops over or runs alongside itself has several
    /// places near any one point; a rider who knows roughly where it is
    /// asks for the one in its own stretch. The answer's
    /// `distance_along` always lies inside the window (a point beyond its
    /// end is answered with the window's end), however long the path's
    /// samples are. A closed path's window wraps through the start. An
    /// `around` that is NaN or infinite, or a `window` that is NaN,
    /// searches the whole path.
    #[must_use]
    pub fn closest_point_near(&self, point: Vec3, around: f32, window: f32) -> PathHit {
        let length = self.length();
        let segments = self.frames.len().saturating_sub(1);
        // A window that is NaN, or wide enough to take in the whole path,
        // and a centre that is nowhere, leave nothing to narrow down.
        if segments == 0 || !(length > 0.0) || !(window * 2.0 < length) || !around.is_finite() {
            return self.closest_point(point);
        }
        let window = window.max(0.0);
        // Segments overlapping the stretch [from, to] of an unwrapped
        // path (at least one, and never one past the last), and the
        // stretch itself, to which the answer is held.
        let stretch = |from: f32, to: f32| -> (usize, usize, f32, f32) {
            let first = self
                .distances
                .partition_point(|&d| d <= from)
                .saturating_sub(1)
                .min(segments - 1);
            let last = self
                .distances
                .partition_point(|&d| d < to)
                .max(first + 1)
                .min(segments);
            (first, last, from, to)
        };
        let centre = self.place(around);
        let (from, to) = (centre - window, centre + window);
        if !self.closed {
            self.closest_in(point, &[stretch(from.max(0.0), to.min(length))])
        } else if from < 0.0 {
            self.closest_in(point, &[stretch(0.0, to), stretch(from + length, length)])
        } else if to > length {
            self.closest_in(point, &[stretch(from, length), stretch(0.0, to - length)])
        } else {
            self.closest_in(point, &[stretch(from, to)])
        }
    }

    /// The nearest place to `point` on the segments in `ranges`: each a
    /// half-open range of segment numbers and the stretch of distances
    /// along the path the answer may come from within them.
    fn closest_in(&self, point: Vec3, ranges: &[(usize, usize, f32, f32)]) -> PathHit {
        let mut best = f32::INFINITY;
        let mut best_segment = ranges.first().map_or(0, |range| range.0);
        let mut best_u = 0.0;
        for &(from, to, near, far) in ranges {
            let mut run = from / RUN;
            while run * RUN < to && run < self.boxes.len() {
                let (low, high) = self.boxes[run];
                let start = (run * RUN).max(from);
                let end = ((run + 1) * RUN).min(to).min(self.frames.len() - 1);
                run += 1;
                let nearest = point.max(low).min(high);
                if (nearest - point).length_squared() >= best {
                    continue;
                }
                for i in start..end {
                    let (a, b) = (self.frames[i].position, self.frames[i + 1].position);
                    let ab = b - a;
                    let length = ab.length_squared();
                    // Samples are distinct, so `length` is positive; a zero
                    // one would give a zero dot product and `u` of zero.
                    let u = ((point - a).dot(ab) / length.max(f32::MIN_POSITIVE)).clamp(0.0, 1.0);
                    // Held to the part of the segment inside the stretch.
                    let (d0, d1) = (self.distances[i], self.distances[i + 1]);
                    let u = if d1 > d0 {
                        u.max((near - d0) / (d1 - d0))
                            .min((far - d0) / (d1 - d0))
                            .clamp(0.0, 1.0)
                    } else {
                        u
                    };
                    let d = (a + ab * u - point).length_squared();
                    if d < best {
                        best = d;
                        best_segment = i;
                        best_u = u;
                    }
                }
            }
        }
        let frame = match self.frames.len() {
            0 => Frame::new(Vec3::ZERO, Vec3::Z, Vec3::Y),
            1 => self.frames[0],
            _ => self.frames[best_segment].blend(&self.frames[best_segment + 1], best_u),
        };
        let distance_along = if self.frames.len() > 1 {
            let (d0, d1) = (
                self.distances[best_segment],
                self.distances[best_segment + 1],
            );
            d0 + (d1 - d0) * best_u
        } else {
            0.0
        };
        let offset = point - frame.position;
        PathHit {
            distance_along,
            position: frame.position,
            frame,
            distance: offset.length(),
            right: offset.dot(frame.binormal),
            up: offset.dot(frame.normal),
        }
    }

    /// The box around the path's samples, or `None` for an empty path.
    #[must_use]
    pub fn bounds(&self) -> Option<Aabb3> {
        let first = self.frames.first()?.position;
        let (low, high) = self
            .frames
            .iter()
            .fold((first, first), |(low, high), frame| {
                (low.min(frame.position), high.max(frame.position))
            });
        Some(Aabb3::new(low, high))
    }

    /// Cuts the path at `distance`: the part before and the part after,
    /// both open, meeting in the same frame.
    #[must_use]
    pub fn split(&self, distance: f32) -> (Self, Self) {
        let d = clamp(distance, 0.0, self.length());
        let cut = self.frame_at_clamped(d);
        let mut before: Vec<Frame> = Vec::new();
        let mut after: Vec<Frame> = vec![cut];
        for (frame, &at) in self.frames.iter().zip(&self.distances) {
            if at < d {
                before.push(*frame);
            } else if at > d {
                after.push(*frame);
            }
        }
        before.push(cut);
        (
            Self::from_frames(&before, false),
            Self::from_frames(&after, false),
        )
    }

    /// Sampling that never wraps, for cutting a closed path at its end.
    fn frame_at_clamped(&self, d: f32) -> Frame {
        match self.frames.last() {
            Some(&last) if self.closed && d >= self.length() => last,
            _ => self.sample(d),
        }
    }

    /// The part of the path between two distances, open.
    #[must_use]
    pub fn slice(&self, from: f32, to: f32) -> Self {
        let length = self.length();
        let (from, to) = (clamp(from, 0.0, length), clamp(to, 0.0, length));
        let (from, to) = (from.min(to), from.max(to));
        self.split(to).0.split(from).1
    }

    /// This path followed by `next`, which is moved rigidly so that its
    /// first frame lands exactly on this path's last: position, heading
    /// and up all continue without a break.
    #[must_use]
    pub fn join(&self, next: &Self) -> Self {
        let (Some(&end), Some(&start)) = (self.frames.last(), next.frames.first()) else {
            return if self.frames.is_empty() {
                next.clone()
            } else {
                self.clone()
            };
        };
        // Express each of `next`'s frames in its own first frame, then
        // rebuild it on this path's last frame.
        let carry_vector = |v: Vec3| {
            end.binormal * v.dot(start.binormal)
                + end.normal * v.dot(start.normal)
                + end.tangent * v.dot(start.tangent)
        };
        let mut frames = self.frames.clone();
        for frame in &next.frames[1..] {
            frames.push(Frame {
                position: end.position + carry_vector(frame.position - start.position),
                tangent: carry_vector(frame.tangent),
                normal: carry_vector(frame.normal),
                binormal: carry_vector(frame.binormal),
            });
        }
        Self::from_frames(&frames, false)
    }

    /// This path followed by `next` where it stands. A gap between the
    /// two is bridged by a straight piece, and `next`'s frames are rolled
    /// as a whole so its up continues this path's without a jump (its own
    /// banking is kept relative to that).
    #[must_use]
    pub fn append(&self, next: &Self) -> Self {
        let (Some(&end), Some(&start)) = (self.frames.last(), next.frames.first()) else {
            return if self.frames.is_empty() {
                next.clone()
            } else {
                self.clone()
            };
        };
        let carried = perpendicular_up(start.tangent, end.normal);
        let roll = start
            .tangent
            .dot(start.normal.cross(carried))
            .atan2(start.normal.dot(carried));
        let mut frames = self.frames.clone();
        frames.extend(next.frames.iter().map(|frame| frame.rolled(roll)));
        Self::from_frames(&frames, false)
    }

    /// The parallel path `right` metres to the right and `up` metres
    /// above this one, measured in each frame. Directions of travel are
    /// recomputed, since an offset curve bends differently; where the
    /// offset is larger than the radius of a bend it is on the inside
    /// of, the part that would run backwards is cut out. Offsets that
    /// are not finite count as zero.
    #[must_use]
    pub fn offset(&self, right: f32, up: f32) -> Self {
        let (right, up) = (finite_or(right, 0.0), finite_or(up, 0.0));
        // Inside a bend tighter than the offset, the offset curve doubles
        // back on itself. Samples that would run backwards are left out,
        // so the path turns a corner there instead of looping.
        let mut frames: Vec<Frame> = Vec::with_capacity(self.frames.len());
        for frame in &self.frames {
            let position = frame.point(right, up);
            let backwards = frames
                .last()
                .is_some_and(|kept: &Frame| (position - kept.position).dot(frame.tangent) <= 0.0);
            if !backwards {
                frames.push(Frame { position, ..*frame });
            }
        }
        let closed = self.closed && frames.len() > 2;
        retangent(&mut frames, closed);
        Self::from_frames(&frames, closed)
    }

    /// How sharply the path bends `distance` metres along, in radians
    /// per metre (one over the radius of the bend; zero on a straight).
    /// Measured between the samples either side of that place.
    #[must_use]
    pub fn curvature(&self, distance: f32) -> f32 {
        if self.frames.len() < 2 || !(self.length() > 0.0) {
            return 0.0;
        }
        let d = self.place(distance);
        let upper = self
            .distances
            .partition_point(|&x| x <= d)
            .clamp(1, self.frames.len() - 1);
        // Widen to the neighbouring samples where there are any, so a
        // bend sampled as short straight chords still reads as a bend.
        let (a, b) = (
            upper.saturating_sub(2),
            (upper + 1).min(self.frames.len() - 1),
        );
        let run = self.distances[b] - self.distances[a];
        if !(run > 0.0) {
            return 0.0;
        }
        let turn = self.frames[a]
            .tangent
            .dot(self.frames[b].tangent)
            .clamp(-1.0, 1.0)
            .acos();
        turn / run
    }

    /// The same path travelled the other way, with the same up.
    #[must_use]
    pub fn reversed(&self) -> Self {
        let frames: Vec<Frame> = self
            .frames
            .iter()
            .rev()
            .map(|frame| Frame {
                position: frame.position,
                tangent: -frame.tangent,
                normal: frame.normal,
                binormal: -frame.binormal,
            })
            .collect();
        let mut path = Self::from_frames(&frames, false);
        path.closed = self.closed;
        path
    }
}

/// Recomputes tangents from neighbouring positions, keeping each frame's
/// up as close to what it was as the new tangent allows.
fn retangent(frames: &mut [Frame], closed: bool) {
    let n = frames.len();
    if n < 2 {
        return;
    }
    let positions: Vec<Vec3> = frames.iter().map(|frame| frame.position).collect();
    for i in 0..n {
        let (before, after) = if closed && n > 2 {
            (
                positions[(i + n - 2) % (n - 1)],
                positions[(i + 1) % (n - 1)],
            )
        } else {
            (
                positions[i.saturating_sub(1)],
                positions[(i + 1).min(n - 1)],
            )
        };
        let tangent = unit_or(after - before, frames[i].tangent);
        frames[i] = Frame::new(positions[i], tangent, frames[i].normal);
    }
}

/// The most samples one segment of a [`PathBuilder`] takes.
const SEGMENT_SAMPLES: u32 = 1 << 16;

/// Builds a composite path out of analytic segments.
///
/// Every segment is described in the frame the previous one ended in —
/// forward, left and up — and ends in a frame the next one continues
/// from, so position, heading and up are continuous across every join
/// by construction. Distances are metres, angles radians.
///
/// Any numbers may be passed. A length, radius, height or angle that is
/// NaN or infinite counts as zero, and so does a starting point that is
/// not finite. Curved segments are sampled finely enough that the
/// heading and the up vector never change by more than the angle step
/// between two samples, within these limits: one segment takes at most
/// 65 536 samples and a whole path at most [`MAX_SAMPLES`] — once those
/// are spent, what follows is sampled more coarsely than asked.
///
/// Two kinds of roll exist and they are different things. [`bank`]
/// tilts the *surface* (superelevation) without changing where the path
/// goes: a banked turn still turns about the unbanked up.
/// [`twist`] and [`corkscrew`] rotate the path's own frame, so what
/// follows is built in the rolled frame — a road twisted half a turn
/// carries on upside down.
///
/// [`bank`]: PathBuilder::bank
/// [`twist`]: PathBuilder::twist
/// [`corkscrew`]: PathBuilder::corkscrew
#[derive(Clone, Debug)]
pub struct PathBuilder {
    frames: Vec<Frame>,
    /// The unbanked frame segments are built in.
    position: Vec3,
    forward: Vec3,
    up: Vec3,
    /// Current bank and the bank the next segment eases to.
    roll: f32,
    target_roll: f32,
    max_step: f32,
    max_angle: f32,
    /// Offset to the right of the line the surface banks about.
    pivot: f32,
}

impl PathBuilder {
    /// Starts a path at `start` heading along `forward` with `up` as its
    /// up (made perpendicular to `forward`).
    #[must_use]
    pub fn new(start: Vec3, forward: Vec3, up: Vec3) -> Self {
        let start = if usable(start) { start } else { Vec3::ZERO };
        let first = Frame::new(start, forward, up);
        Self {
            frames: vec![first],
            position: start,
            forward: first.tangent,
            up: first.normal,
            roll: 0.0,
            target_roll: 0.0,
            max_step: 0.5,
            max_angle: 0.1,
            pivot: 0.0,
        }
    }

    /// Sets the longest distance between samples on curved segments
    /// (default half a metre).
    #[must_use]
    pub fn step(mut self, max_step: f32) -> Self {
        self.max_step = clamp(max_step, 1e-4, f32::MAX);
        self
    }

    /// Sets the largest change of heading between samples, in radians
    /// (default 0.1, about six degrees).
    #[must_use]
    pub fn angle_step(mut self, max_angle: f32) -> Self {
        self.max_angle = clamp(max_angle, 1e-4, core::f32::consts::PI);
        self
    }

    /// Sets the bank the path will have reached by the end of the next
    /// segment, easing there smoothly from the current bank; it then
    /// holds until changed. Positive leans the up vector to the right.
    #[must_use]
    pub fn bank(mut self, roll: f32) -> Self {
        self.target_roll = finite_or(roll, 0.0);
        self
    }

    /// Sets the line the surface pivots about when it banks: `right`
    /// metres to the right of the centre line (negative: to the left).
    /// With the pivot on a road's inner edge, banking lifts the rest of
    /// the road while that edge stays exactly where an unbanked road
    /// would have it — level with whatever joins on. The default, zero,
    /// banks about the centre line. Change it while the path is level.
    #[must_use]
    pub fn bank_pivot(mut self, right: f32) -> Self {
        self.pivot = finite_or(right, 0.0);
        self
    }

    /// The frame the next segment will start in, including the bank.
    #[must_use]
    pub fn end(&self) -> Frame {
        let level = Frame::new(self.position, self.forward, self.up);
        let rolled = level.rolled(self.roll);
        Frame {
            position: level.position + (level.binormal - rolled.binormal) * self.pivot,
            ..rolled
        }
    }

    /// The length of the path so far, in metres.
    #[must_use]
    pub fn length(&self) -> f32 {
        self.frames
            .windows(2)
            .map(|pair| (pair[1].position - pair[0].position).length())
            .sum()
    }

    /// A first guess at how many samples a segment needs.
    fn samples(&self, length: f32, turning: f32) -> u32 {
        let by_distance = (length.abs() / self.max_step).ceil();
        let by_angle = (turning.abs() / self.max_angle).ceil();
        // The cast saturates and sends NaN to zero.
        (by_distance.max(by_angle) as u32).clamp(1, SEGMENT_SAMPLES)
    }

    /// Appends a segment. `shape` maps `s` in `(0, 1]` to the local
    /// position, direction of travel and up, in the current frame's
    /// axes: `x` left, `y` up, `z` forward. `count` samples are taken,
    /// or with `refine` as many more as it takes for no step to turn the
    /// heading or the up vector by more than the angle step.
    fn emit(&mut self, count: u32, refine: bool, shape: impl Fn(f32) -> (Vec3, Vec3, Vec3)) {
        let base = Frame::new(self.position, self.forward, self.up);
        let (from, to) = (self.roll, self.target_roll);
        let pivot = self.pivot;
        let frame_at = |s: f32| -> (Frame, Frame) {
            let (p, t, u) = shape(s);
            let level = Frame::new(
                base.transform_point(p),
                base.transform_vector(t),
                base.transform_vector(u),
            );
            let rolled = level.rolled(from + (to - from) * smooth(s));
            let banked = Frame {
                position: level.position + (level.binormal - rolled.binormal) * pivot,
                ..rolled
            };
            (level, banked)
        };
        let room = MAX_SAMPLES.saturating_sub(self.frames.len()).max(1) as u32;
        let most = SEGMENT_SAMPLES.min(room);
        let mut count = count.clamp(1, most);
        if refine {
            let start = base.rolled(from);
            for _ in 0..8 {
                // The sharpest turn any one step makes at this count.
                let mut worst = 0.0_f32;
                let mut previous = start;
                for i in 1..=count {
                    let (_, frame) = frame_at(i as f32 / count as f32);
                    let heading = previous.tangent.dot(frame.tangent).clamp(-1.0, 1.0).acos();
                    let lean = previous.normal.dot(frame.normal).clamp(-1.0, 1.0).acos();
                    worst = worst.max(heading).max(lean);
                    previous = frame;
                }
                let excess = worst / self.max_angle;
                if !(excess > 1.0) || count >= most {
                    break;
                }
                count = ((count as f32 * excess * 1.1).ceil() as u32).clamp(count + 1, most);
            }
        }
        let mut last = base;
        for i in 1..=count {
            let (level, banked) = frame_at(i as f32 / count as f32);
            last = level;
            self.frames.push(banked);
        }
        // A shape that ran off to infinity leaves the path where it was.
        if usable(last.position) {
            self.position = last.position;
            self.forward = last.tangent;
            self.up = last.normal;
        }
        self.roll = to;
    }

    /// A straight piece `length` metres long.
    #[must_use]
    pub fn straight(mut self, length: f32) -> Self {
        let length = finite_or(length, 0.0);
        // Only a changing bank needs samples along a straight.
        let count = if (self.roll - self.target_roll).abs() > 1e-6 {
            self.samples(length, (self.roll - self.target_roll) * 2.0)
        } else {
            1
        };
        self.emit(count, true, |s| {
            (Vec3::new(0.0, 0.0, length * s), Vec3::Z, Vec3::Y)
        });
        self
    }

    /// A circular arc of `radius` about the up axis, turning through
    /// `angle` radians: positive to the left, negative to the right.
    #[must_use]
    pub fn turn(mut self, radius: f32, angle: f32) -> Self {
        let (radius, angle) = (finite_or(radius, 0.0), finite_or(angle, 0.0));
        let (side, sweep) = (if angle < 0.0 { -1.0 } else { 1.0 }, angle.abs());
        let count = self.samples(radius * sweep, sweep);
        self.emit(count, true, |s| {
            let (sin, cos) = (sweep * s).sin_cos();
            (
                Vec3::new(side * radius * (1.0 - cos), 0.0, radius * sin),
                Vec3::new(side * sin, 0.0, cos),
                Vec3::Y,
            )
        });
        self
    }

    /// A circular arc of `radius` in the vertical plane, pitching
    /// through `angle` radians: positive nose-up, negative nose-down. A
    /// short one is a ramp's kicker; a half turn takes the path onto its
    /// back.
    #[must_use]
    pub fn pitch(mut self, radius: f32, angle: f32) -> Self {
        let (radius, angle) = (finite_or(radius, 0.0), finite_or(angle, 0.0));
        let (side, sweep) = (if angle < 0.0 { -1.0 } else { 1.0 }, angle.abs());
        let count = self.samples(radius * sweep, sweep);
        self.emit(count, true, |s| {
            let (sin, cos) = (sweep * s).sin_cos();
            (
                Vec3::new(0.0, side * radius * (1.0 - cos), radius * sin),
                Vec3::new(0.0, side * sin, cos),
                Vec3::new(0.0, cos, -side * sin),
            )
        });
        self
    }

    /// A height profile over a run of `length` metres forward: `height`
    /// maps `s` in `[0, 1]` to the height and its derivative with
    /// respect to `s`. The profile should start level (zero derivative)
    /// at zero height for the join to be smooth.
    fn profile(
        &mut self,
        length: f32,
        steepest: f32,
        waves: f32,
        height: impl Fn(f32) -> (f32, f32),
    ) {
        // Each wave climbs to the steepest slope and comes back down it,
        // twice over; eight samples a wave is the least that shows one.
        let turning = 4.0 * waves * (steepest / length.abs().max(1e-6)).atan();
        let count = self
            .samples(length.hypot(steepest), turning)
            .max((8.0 * waves) as u32);
        self.emit(count, true, |s| {
            let (y, dy) = height(s);
            let tangent = Vec3::new(0.0, dy, length);
            (
                Vec3::new(0.0, y, length * s),
                tangent,
                Vec3::new(0.0, length, -dy),
            )
        });
    }

    /// A cosine hill: over `length` metres forward the path rises
    /// `height` and comes back down to the level it started at.
    #[must_use]
    pub fn crest(mut self, length: f32, height: f32) -> Self {
        let (length, height) = (finite_or(length, 0.0), finite_or(height, 0.0));
        self.profile(length, height * core::f32::consts::PI, 1.0, |s| {
            let (sin, cos) = (TAU * s).sin_cos();
            (height * 0.5 * (1.0 - cos), height * 0.5 * TAU * sin)
        });
        self
    }

    /// A cosine hollow: the mirror of [`PathBuilder::crest`], `depth`
    /// metres down and back.
    #[must_use]
    pub fn dip(self, length: f32, depth: f32) -> Self {
        self.crest(length, -depth)
    }

    /// A cosine ramp to a new level: over `length` metres forward the
    /// path climbs `height` (negative: descends) and is level again at
    /// the end.
    #[must_use]
    pub fn rise(mut self, length: f32, height: f32) -> Self {
        let pi = core::f32::consts::PI;
        let (length, height) = (finite_or(length, 0.0), finite_or(height, 0.0));
        self.profile(length, height * pi * 0.5, 0.5, |s| {
            let (sin, cos) = (pi * s).sin_cos();
            (height * 0.5 * (1.0 - cos), height * 0.5 * pi * sin)
        });
        self
    }

    /// A row of `count` cosine bumps (at least one, at most 8192), each
    /// `height` tall, over `length` metres forward. Every bump gets at
    /// least eight samples, however gentle.
    #[must_use]
    pub fn bumps(mut self, length: f32, height: f32, count: u32) -> Self {
        let (length, height) = (finite_or(length, 0.0), finite_or(height, 0.0));
        let waves = count.clamp(1, SEGMENT_SAMPLES / 8) as f32;
        self.profile(length, height * core::f32::consts::PI * waves, waves, |s| {
            let (sin, cos) = (TAU * waves * s).sin_cos();
            (height * 0.5 * (1.0 - cos), height * 0.5 * TAU * waves * sin)
        });
        self
    }

    /// A lane change: over `length` metres forward the path shifts
    /// `lateral` metres sideways (positive left) on a cosine, and heads
    /// the same way at the end as at the start.
    #[must_use]
    pub fn s_bend(mut self, length: f32, lateral: f32) -> Self {
        let (length, lateral) = (finite_or(length, 0.0), finite_or(lateral, 0.0));
        let pi = core::f32::consts::PI;
        let turning = 4.0 * (lateral * pi * 0.5 / length.abs().max(1e-6)).atan();
        let count = self.samples(length.hypot(lateral), turning);
        self.emit(count, true, |s| {
            let (sin, cos) = (pi * s).sin_cos();
            (
                Vec3::new(lateral * 0.5 * (1.0 - cos), 0.0, length * s),
                Vec3::new(lateral * 0.5 * pi * sin, 0.0, length),
                Vec3::Y,
            )
        });
        self
    }

    /// A vertical loop of `radius`: up, over and back down to the level
    /// and heading it started with, the up vector pointing at the loop's
    /// centre all the way round. `lateral` shifts the exit sideways
    /// (positive left) so the way out clears the way in.
    #[must_use]
    pub fn vertical_loop(mut self, radius: f32, lateral: f32) -> Self {
        let (radius, lateral) = (finite_or(radius, 0.0), finite_or(lateral, 0.0));
        let pi = core::f32::consts::PI;
        let count = self.samples(TAU * radius, TAU);
        self.emit(count, true, |s| {
            let (sin, cos) = (TAU * s).sin_cos();
            let (shift_sin, shift_cos) = (pi * s).sin_cos();
            (
                Vec3::new(
                    lateral * 0.5 * (1.0 - shift_cos),
                    radius * (1.0 - cos),
                    radius * sin,
                ),
                Vec3::new(
                    lateral * 0.5 * pi * shift_sin,
                    TAU * radius * sin,
                    TAU * radius * cos,
                ),
                Vec3::new(0.0, cos, -sin),
            )
        });
        self
    }

    /// A climbing turn: `turns` times round a vertical axis `radius`
    /// away (positive turns to the left), gaining `rise` metres
    /// (negative: descending). The climb eases in and out over a quarter
    /// turn at each end, so the path is level where it joins its
    /// neighbours and climbs at a constant grade in between.
    #[must_use]
    pub fn helix(mut self, radius: f32, turns: f32, rise: f32) -> Self {
        let (radius, turns, rise) = (
            finite_or(radius, 0.0),
            finite_or(turns, 0.0),
            finite_or(rise, 0.0),
        );
        let (side, sweep) = (if turns < 0.0 { -1.0 } else { 1.0 }, turns.abs() * TAU);
        if !(sweep > 0.0) {
            return self.rise(radius, rise);
        }
        // Share of the length spent easing at each end.
        let ease = (0.25 / turns.abs()).min(0.5);
        let peak = 1.0 / (1.0 - ease);
        let climb = move |s: f32| -> (f32, f32) {
            if s < ease {
                (peak * s * s / (2.0 * ease), peak * s / ease)
            } else if s > 1.0 - ease {
                let r = 1.0 - s;
                (1.0 - peak * r * r / (2.0 * ease), peak * r / ease)
            } else {
                (peak * (s - 0.5 * ease), peak)
            }
        };
        let count = self.samples((radius * sweep).hypot(rise), sweep);
        self.emit(count, true, |s| {
            let (sin, cos) = (sweep * s).sin_cos();
            let (y, dy) = climb(s);
            (
                Vec3::new(side * radius * (1.0 - cos), rise * y, radius * sin),
                Vec3::new(side * radius * sweep * sin, rise * dy, radius * sweep * cos),
                Vec3::Y,
            )
        });
        self
    }

    /// A roll about the path's own centre line: over `length` metres
    /// forward the frame rotates `angle` radians about the direction of
    /// travel (positive clockwise seen from behind), easing in and out.
    /// What follows is built in the rolled frame.
    #[must_use]
    pub fn twist(mut self, length: f32, angle: f32) -> Self {
        let (length, angle) = (finite_or(length, 0.0), finite_or(angle, 0.0));
        let count = self.samples(length, angle);
        self.emit(count, true, |s| {
            let (sin, cos) = (angle * smooth(s)).sin_cos();
            (
                Vec3::new(0.0, 0.0, length * s),
                Vec3::Z,
                Vec3::new(-sin, cos, 0.0),
            )
        });
        self
    }

    /// A corkscrew: over `length` metres forward the path rolls `turns`
    /// times (positive clockwise seen from behind) around an axis
    /// `radius` above where it started, its up vector pointing at that
    /// axis throughout. The roll eases in and out, so the path leaves
    /// and arrives heading straight on.
    #[must_use]
    pub fn corkscrew(mut self, length: f32, radius: f32, turns: f32) -> Self {
        let (length, radius, turns) = (
            finite_or(length, 0.0),
            finite_or(radius, 0.0),
            finite_or(turns, 0.0),
        );
        let sweep = turns * TAU;
        let count = self.samples(length.hypot(radius * sweep), sweep);
        self.emit(count, true, |s| {
            let phase = sweep * smooth(s);
            let rate = sweep * 6.0 * s * (1.0 - s);
            let (sin, cos) = phase.sin_cos();
            (
                Vec3::new(radius * sin, radius * (1.0 - cos), length * s),
                Vec3::new(radius * cos * rate, radius * sin * rate, length),
                Vec3::new(-sin, cos, 0.0),
            )
        });
        self
    }

    /// A segment of any shape: `shape` maps `s` in `[0, 1]` to a
    /// position and an up direction in the current frame's axes (`x`
    /// left, `y` up, `z` forward), sampled `samples` times (at least
    /// once, at most 65 536 times). The direction of travel is measured
    /// from the positions. For a smooth
    /// join the shape should start at the origin heading along `+Z` with
    /// `+Y` up.
    #[must_use]
    pub fn custom(mut self, samples: u32, shape: impl Fn(f32) -> (Vec3, Vec3)) -> Self {
        let samples = samples.clamp(1, SEGMENT_SAMPLES);
        let h = 0.25 / samples as f32;
        self.emit(samples, false, |s| {
            let (position, up) = shape(s);
            let ahead = shape((s + h).min(1.0)).0;
            let behind = shape((s - h).max(0.0)).0;
            (position, ahead - behind, up)
        });
        self
    }

    /// The finished open path.
    #[must_use]
    pub fn build(self) -> Path {
        Path::from_frames(&self.frames, false)
    }

    /// The finished path as a loop: the end is joined back to the start
    /// (by a straight piece if they do not already meet).
    #[must_use]
    pub fn build_closed(self) -> Path {
        Path::from_frames(&self.frames, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curve::{Arc, CatmullRom};

    fn orthonormal(frame: &Frame) -> bool {
        (frame.tangent.length() - 1.0).abs() < 1e-4
            && (frame.normal.length() - 1.0).abs() < 1e-4
            && frame.tangent.dot(frame.normal).abs() < 1e-4
            && (frame.binormal - frame.tangent.cross(frame.normal)).length() < 1e-4
    }

    #[test]
    fn sampling_by_distance_is_uniform_and_frames_stay_orthonormal() {
        let curve = CatmullRom::centripetal(
            vec![
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(5.0, 1.0, 0.0),
                Vec3::new(6.0, 3.0, 4.0),
                Vec3::new(0.0, 5.0, 8.0),
                Vec3::new(-4.0, 2.0, 3.0),
            ],
            false,
        );
        let path = Path::from_curve(&curve, 400, Vec3::Y, false);
        let frames = path.sample_even(51);
        let step = path.length() / 50.0;
        for pair in frames.windows(2) {
            let chord = (pair[1].position - pair[0].position).length();
            assert!(
                chord <= step * 1.0001 && chord > step * 0.95,
                "{chord} vs {step}"
            );
            assert!(orthonormal(&pair[1]));
        }
        // Rotation-minimising: the normal never turns faster than the
        // tangent does.
        for pair in path.frames().windows(2) {
            let turn = pair[0].tangent.dot(pair[1].tangent).clamp(-1.0, 1.0).acos();
            let spin = pair[0].normal.dot(pair[1].normal).clamp(-1.0, 1.0).acos();
            assert!(
                spin <= turn + 2e-3,
                "normal spun {spin} while the tangent turned {turn}"
            );
        }
    }

    #[test]
    fn a_closed_path_returns_to_its_first_frame() {
        // A tilted circle with a wobble: the carried frame comes back
        // rolled, and the correction must close it.
        let points: Vec<Vec3> = (0..64)
            .map(|i| {
                let a = TAU * i as f32 / 64.0;
                Vec3::new(4.0 * a.cos(), (2.0 * a).sin(), 4.0 * a.sin())
            })
            .collect();
        let path = Path::from_points(&points, Vec3::Y, true);
        assert!(path.is_closed());
        let (first, last) = (path.frames()[0], path.frames()[path.point_count() - 1]);
        assert!((first.normal - last.normal).length() < 1e-4);
        assert!((first.position - last.position).length() < 1e-6);
        // Wrapping samples the same place.
        let a = path.sample(1.0);
        let b = path.sample(1.0 + path.length());
        assert!((a.position - b.position).length() < 1e-3);
    }

    #[test]
    fn composite_segments_join_with_continuous_frames() {
        let path = PathBuilder::new(Vec3::new(1.0, 2.0, 3.0), Vec3::new(1.0, 0.0, 1.0), Vec3::Y)
            .step(0.25)
            .straight(10.0)
            .turn(15.0, 1.2)
            .bank(0.4)
            .turn(20.0, -0.8)
            .bank(0.0)
            .crest(30.0, 4.0)
            .dip(20.0, 2.0)
            .rise(25.0, 5.0)
            .s_bend(30.0, 6.0)
            .vertical_loop(8.0, 3.0)
            .helix(12.0, 1.5, 9.0)
            .pitch(10.0, 0.3)
            .pitch(10.0, -0.3)
            .twist(20.0, core::f32::consts::PI)
            .corkscrew(40.0, 5.0, 1.0)
            .straight(5.0)
            .build();
        assert!(path.length() > 300.0);
        for pair in path.frames().windows(2) {
            assert!(orthonormal(&pair[1]));
            let gap = (pair[1].position - pair[0].position).length();
            let turn = pair[0].tangent.dot(pair[1].tangent).clamp(-1.0, 1.0).acos();
            let spin = pair[0].normal.dot(pair[1].normal).clamp(-1.0, 1.0).acos();
            // No kink in heading and no jump in up anywhere, joins included.
            assert!(turn < 0.2, "heading kinked by {turn} rad over {gap} m");
            assert!(spin < 0.2, "up jumped by {spin} rad over {gap} m");
            // And the path really goes where its tangents point.
            let along = (pair[1].position - pair[0].position).dot(pair[0].tangent) / gap.max(1e-3);
            assert!(gap <= 1e-3 || along > 0.97, "tangent disagrees: {along}");
        }
    }

    #[test]
    fn segments_end_where_their_geometry_says() {
        let quarter = core::f32::consts::FRAC_PI_2;
        let end = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
            .turn(10.0, quarter)
            .end();
        // A left quarter turn of radius ten ends ten to the left (+X),
        // ten forward, heading left.
        assert!((end.position - Vec3::new(10.0, 0.0, 10.0)).length() < 1e-3);
        assert!((end.tangent - Vec3::X).length() < 1e-4);
        assert!(
            (end.binormal - Vec3::Z).length() < 1e-4,
            "right of heading +X is +Z"
        );

        let end = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
            .vertical_loop(6.0, 2.0)
            .end();
        assert!((end.position - Vec3::new(2.0, 0.0, 0.0)).length() < 1e-3);
        assert!((end.tangent - Vec3::Z).length() < 1e-3);
        assert!((end.normal - Vec3::Y).length() < 1e-3);

        let end = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
            .helix(5.0, 2.0, 8.0)
            .end();
        assert!((end.position - Vec3::new(0.0, 8.0, 0.0)).length() < 1e-2);
        assert!((end.tangent - Vec3::Z).length() < 1e-3);

        let end = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
            .rise(20.0, 3.0)
            .s_bend(20.0, -4.0)
            .end();
        assert!((end.position - Vec3::new(-4.0, 3.0, 40.0)).length() < 1e-3);

        // Half a twist leaves the road upside down, still heading on.
        let end = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
            .twist(10.0, core::f32::consts::PI)
            .end();
        assert!((end.normal + Vec3::Y).length() < 1e-3);

        // Banking leans the up to the right (-X) without moving the path.
        let banked = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
            .bank(0.5)
            .straight(10.0)
            .end();
        assert!((banked.position - Vec3::new(0.0, 0.0, 10.0)).length() < 1e-5);
        assert!((banked.normal - Vec3::new(-(0.5_f32.sin()), 0.5_f32.cos(), 0.0)).length() < 1e-4);
    }

    #[test]
    fn closest_point_split_join_and_offset_agree() {
        let arc = Arc {
            center: Vec3::ZERO,
            axis: Vec3::Y,
            start: Vec3::new(10.0, 0.0, 0.0),
            angle: core::f32::consts::PI,
        };
        let path = Path::from_curve(&arc, 256, Vec3::Y, false);
        assert!((path.length() - 10.0 * core::f32::consts::PI).abs() < 2e-3);
        // A point outside the arc, a quarter of the way round.
        let angle = core::f32::consts::FRAC_PI_4;
        let query = rotate_about(Vec3::new(12.0, 1.0, 0.0), Vec3::Y, angle);
        let hit = path.closest_point(query);
        assert!((hit.distance_along - 10.0 * angle).abs() < 0.02);
        assert!((hit.up - 1.0).abs() < 1e-3);
        assert!((hit.right.abs() - 2.0).abs() < 1e-2);
        // Brute force over a fine resampling agrees.
        let brute = (0..=4000)
            .map(|i| path.length() * i as f32 / 4000.0)
            .min_by(|&a, &b| {
                let (da, db) = (
                    (path.sample(a).position - query).length(),
                    (path.sample(b).position - query).length(),
                );
                da.total_cmp(&db)
            })
            .unwrap();
        assert!((brute - hit.distance_along).abs() < 0.02);

        let (head, tail) = path.split(7.0);
        assert!((head.length() - 7.0).abs() < 1e-3);
        assert!((head.length() + tail.length() - path.length()).abs() < 1e-3);
        let whole = head.join(&tail);
        assert!((whole.length() - path.length()).abs() < 1e-3);
        let end = whole.sample(whole.length());
        assert!((end.position - path.sample(path.length()).position).length() < 1e-2);

        // The parallel curve on the outside of a radius-ten arc has radius
        // ten plus the offset; the query point above lies outside, so the
        // sign of its `right` says which side that is.
        let outside = if hit.right > 0.0 { 2.0 } else { -2.0 };
        let wide = path.offset(outside, 0.0);
        assert!((wide.length() - 12.0 * core::f32::consts::PI).abs() < 5e-3);
        let narrow = path.offset(-outside, 0.0);
        assert!((narrow.length() - 8.0 * core::f32::consts::PI).abs() < 5e-3);
        assert!(
            (path.reversed().sample(0.0).position - path.sample(path.length()).position).length()
                < 1e-5
        );
    }

    #[test]
    fn a_windowed_search_picks_the_riders_own_stretch() {
        // A helix stacked over itself: the same spot in plan on every
        // turn, six metres apart in height.
        let path = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
            .helix(10.0, 3.0, 18.0)
            .build();
        let turn = path.length() / 3.0;
        let spot = path.sample(0.4 * turn);
        // A point three metres above the first turn is nearer the first
        // turn overall, but a rider on the second finds the second.
        let query = spot.position + Vec3::Y * 2.9;
        let global = path.closest_point(query);
        assert!((global.distance_along - 0.4 * turn).abs() < 1.0);
        let local = path.closest_point_near(query, 1.4 * turn, 0.3 * turn);
        assert!(
            (local.distance_along - 1.4 * turn).abs() < 1.0,
            "{}",
            local.distance_along
        );
        assert!(local.up < 0.0, "the query is below the second turn");
        // A closed circuit's window wraps through the start.
        let ring = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
            .turn(10.0, TAU)
            .build_closed();
        let near_end = ring.sample(ring.length() - 0.5);
        let hit = ring.closest_point_near(near_end.position, 1.0, 4.0);
        assert!((hit.distance_along - (ring.length() - 0.5)).abs() < 1e-2);
        // A circle of radius ten bends a tenth of a radian per metre; a
        // straight does not bend at all.
        assert!(
            (ring.curvature(20.0) - 0.1).abs() < 2e-3,
            "{}",
            ring.curvature(20.0)
        );
        let line = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
            .straight(5.0)
            .build();
        assert!(line.curvature(2.0).abs() < 1e-3);
        let bounds = ring.bounds().unwrap();
        assert!((bounds.max().x - 20.0).abs() < 1e-2 && bounds.min().x.abs() < 1e-2);
    }

    #[test]
    fn a_frame_rotation_carries_local_axes_onto_the_frame() {
        let frame =
            Frame::new(Vec3::new(1.0, 2.0, 3.0), Vec3::new(1.0, 1.0, 0.0), Vec3::Y).rolled(0.3);
        let q = frame.rotation();
        assert!((q.rotate(Vec3::Z) - frame.tangent).length() < 1e-4);
        assert!((q.rotate(Vec3::Y) - frame.normal).length() < 1e-4);
        assert!((q.rotate(Vec3::X) + frame.binormal).length() < 1e-4);
        let m = frame.to_mat4();
        assert!(
            (m.transform_point(Vec3::new(0.0, 0.0, 1.0)) - (frame.position + frame.tangent))
                .length()
                < 1e-5
        );
        assert!(
            (frame.transform_point(Vec3::new(-1.0, 0.0, 0.0)) - frame.point(1.0, 0.0)).length()
                < 1e-5
        );
    }

    #[test]
    fn a_turn_banked_about_its_inner_edge_keeps_that_edge_level() {
        // A left-hand bend, eight metres wide, banked into the bend and
        // back out, pivoting on the inside (left) edge.
        let half = 4.0;
        let path = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
            .step(0.5)
            .bank_pivot(-half)
            .straight(5.0)
            .bank(-0.4)
            .turn(30.0, 0.6)
            .bank(0.0)
            .turn(30.0, 0.6)
            .straight(5.0)
            .build();
        let mut highest = 0.0_f32;
        for frame in path.frames() {
            let inner = frame.point(-half, 0.0);
            assert!(
                inner.y.abs() < 1e-4,
                "the inner edge left the ground: {inner:?}"
            );
            highest = highest.max(frame.point(half, 0.0).y);
        }
        // The outer edge rises by the full width times the bank's sine.
        assert!(
            (highest - 2.0 * half * 0.4_f32.sin()).abs() < 1e-2,
            "{highest}"
        );
        // Level again at the end, and where an unbanked turn would end.
        let flat = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
            .straight(5.0)
            .turn(30.0, 1.2)
            .straight(5.0)
            .end();
        let end = path.sample(path.length());
        assert!((end.position - flat.position).length() < 1e-3);
        assert!((end.normal - Vec3::Y).length() < 1e-4);
    }

    #[test]
    fn pivoted_banking_keeps_the_pivot_line_fixed() {
        let straight = Path::from_points(&[Vec3::ZERO, Vec3::new(0.0, 0.0, 40.0)], Vec3::Y, false)
            .resample(1.0);
        let pivot = 3.0;
        let banked = straight.with_roll_about(&[(10.0, 0.0), (20.0, 0.4), (30.0, 0.0)], pivot);
        for (before, after) in straight.frames().iter().zip(banked.frames()) {
            // The line three metres to the right has not moved.
            let (a, b) = (before.point(pivot, 0.0), after.point(pivot, 0.0));
            assert!((a - b).length() < 1e-4, "{a:?} vs {b:?}");
        }
        let apex = banked.sample(20.0);
        // Rolling right about a pivot on the right lifts the centre.
        assert!(apex.position.y > 1.0);
    }

    #[test]
    fn carrying_a_frame_across_no_step_keeps_the_frame_but_follows_the_heading() {
        // No step: nothing to reflect across; the second reflection turns
        // the normal with the change of heading.
        let kept = carried_normal(Vec3::Z, Vec3::Y, Vec3::ZERO, Vec3::Z);
        assert!((kept - Vec3::Y).length() < 1e-6);
        let turned = carried_normal(Vec3::Z, Vec3::Y, Vec3::ZERO, Vec3::X);
        assert!((turned.length() - 1.0).abs() < 1e-5);
        assert!(turned.dot(Vec3::X).abs() < 1e-5);
    }
}
