//! Immediate-mode debug drawing: lines and wire shapes collected into a
//! list each frame.

use renew_math::{Aabb3, Mat4, Vec3};

use crate::xmath::{any_perpendicular, project_point};

/// Whether debug geometry is hidden by the scene in front of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DebugDepth {
    /// Occluded by nearer scene geometry.
    #[default]
    Tested,
    /// Drawn on top of everything, after post-processing.
    Overlay,
}

/// Floats in one line record: `a.xyz`, width in pixels, `b.xyz`, zero, RGBA.
pub(crate) const LINE_RECORD_FLOATS: usize = 12;
/// Bytes in one line record.
pub(crate) const LINE_RECORD_BYTES: u32 = 48;
/// The most cells along one side of a debug grid.
const MAX_GRID_CELLS: u32 = 1024;
/// Segments used for a full circle.
const CIRCLE_SEGMENTS: u32 = 32;

/// Lines and wire shapes for one frame. Colours are linear with straight
/// alpha. A segment with an end, width or colour that is not a finite
/// number is left out when the frame is rendered and counted in
/// [`FrameStats::overlays_invalid`](crate::FrameStats).
#[derive(Clone, Debug)]
pub struct DebugDraw {
    tested: Vec<[f32; LINE_RECORD_FLOATS]>,
    overlay: Vec<[f32; LINE_RECORD_FLOATS]>,
    width: f32,
}

impl Default for DebugDraw {
    fn default() -> Self {
        Self::new()
    }
}

impl DebugDraw {
    /// The line width a fresh or cleared list starts with, pixels.
    pub const DEFAULT_LINE_WIDTH: f32 = 1.5;

    /// An empty list.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            tested: Vec::new(),
            overlay: Vec::new(),
            width: Self::DEFAULT_LINE_WIDTH,
        }
    }

    /// Empties the list, keeping its capacity, and restores the default line width.
    pub fn clear(&mut self) {
        self.tested.clear();
        self.overlay.clear();
        self.width = Self::DEFAULT_LINE_WIDTH;
    }

    /// Whether nothing has been drawn.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tested.is_empty() && self.overlay.is_empty()
    }

    /// Sets the width, in pixels, of the lines drawn by the calls that follow.
    pub fn set_line_width(&mut self, pixels: f32) {
        self.width = pixels.max(0.25);
    }

    /// The line records of one depth mode.
    pub(crate) fn lines(&self, depth: DebugDepth) -> &[[f32; LINE_RECORD_FLOATS]] {
        match depth {
            DebugDepth::Tested => &self.tested,
            DebugDepth::Overlay => &self.overlay,
        }
    }

    /// A line from `a` to `b`.
    pub fn line(&mut self, a: Vec3, b: Vec3, color: [f32; 4], depth: DebugDepth) {
        let record = [
            a.x, a.y, a.z, self.width, b.x, b.y, b.z, 0.0, color[0], color[1], color[2], color[3],
        ];
        match depth {
            DebugDepth::Tested => self.tested.push(record),
            DebugDepth::Overlay => self.overlay.push(record),
        }
    }

    /// Lines joining consecutive points; `closed` joins the last back to the first.
    pub fn polyline(&mut self, points: &[Vec3], closed: bool, color: [f32; 4], depth: DebugDepth) {
        for pair in points.windows(2) {
            self.line(pair[0], pair[1], color, depth);
        }
        if closed && points.len() > 2 {
            self.line(points[points.len() - 1], points[0], color, depth);
        }
    }

    /// The twelve edges of the box `[-half_extents, half_extents]` placed by `transform`.
    pub fn wire_box(
        &mut self,
        transform: Mat4,
        half_extents: Vec3,
        color: [f32; 4],
        depth: DebugDepth,
    ) {
        let corner = |index: u32| {
            let sign = |bit: u32| if index & bit == 0 { -1.0 } else { 1.0 };
            transform.transform_point(Vec3::new(
                sign(1) * half_extents.x,
                sign(2) * half_extents.y,
                sign(4) * half_extents.z,
            ))
        };
        self.box_edges(&corner, color, depth);
    }

    /// The twelve edges of an axis-aligned box.
    pub fn wire_aabb(&mut self, aabb: Aabb3, color: [f32; 4], depth: DebugDepth) {
        let (low, high) = (aabb.min(), aabb.max());
        let corner = |index: u32| {
            Vec3::new(
                if index & 1 == 0 { low.x } else { high.x },
                if index & 2 == 0 { low.y } else { high.y },
                if index & 4 == 0 { low.z } else { high.z },
            )
        };
        self.box_edges(&corner, color, depth);
    }

    /// The edges between eight corners indexed by three bits (x, y, z).
    fn box_edges(&mut self, corner: &dyn Fn(u32) -> Vec3, color: [f32; 4], depth: DebugDepth) {
        for index in 0..8_u32 {
            for bit in [1, 2, 4] {
                if index & bit == 0 {
                    self.line(corner(index), corner(index | bit), color, depth);
                }
            }
        }
    }

    /// Three great circles of a sphere.
    pub fn wire_sphere(&mut self, center: Vec3, radius: f32, color: [f32; 4], depth: DebugDepth) {
        self.arc(
            center,
            Vec3::X,
            Vec3::Y,
            radius,
            0.0,
            core::f32::consts::TAU,
            color,
            depth,
        );
        self.arc(
            center,
            Vec3::Y,
            Vec3::Z,
            radius,
            0.0,
            core::f32::consts::TAU,
            color,
            depth,
        );
        self.arc(
            center,
            Vec3::Z,
            Vec3::X,
            radius,
            0.0,
            core::f32::consts::TAU,
            color,
            depth,
        );
    }

    /// A circle of `radius` around `center` in the plane facing `normal`.
    pub fn circle(
        &mut self,
        center: Vec3,
        normal: Vec3,
        radius: f32,
        color: [f32; 4],
        depth: DebugDepth,
    ) {
        let Some(normal) = normal.try_normalize() else {
            return;
        };
        let side = any_perpendicular(normal);
        let other = normal.cross(side);
        self.arc(
            center,
            side,
            other,
            radius,
            0.0,
            core::f32::consts::TAU,
            color,
            depth,
        );
    }

    /// Part of a circle spanned by two perpendicular unit axes, from angle `from` to `to`.
    #[expect(
        clippy::too_many_arguments,
        reason = "an arc is a centre, a plane, a radius, a span and a look"
    )]
    fn arc(
        &mut self,
        center: Vec3,
        axis_a: Vec3,
        axis_b: Vec3,
        radius: f32,
        from: f32,
        to: f32,
        color: [f32; 4],
        depth: DebugDepth,
    ) {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "a handful of segments"
        )]
        let segments =
            (((to - from).abs() / core::f32::consts::TAU * CIRCLE_SEGMENTS as f32).ceil() as u32)
                .max(2);
        let point = |step: u32| {
            #[expect(clippy::cast_precision_loss, reason = "a handful of segments")]
            let angle = from + (to - from) * (step as f32 / segments as f32);
            center + axis_a * (angle.cos() * radius) + axis_b * (angle.sin() * radius)
        };
        for step in 0..segments {
            self.line(point(step), point(step + 1), color, depth);
        }
    }

    /// A capsule: the surface `radius` away from the segment `a`–`b`.
    pub fn wire_capsule(
        &mut self,
        a: Vec3,
        b: Vec3,
        radius: f32,
        color: [f32; 4],
        depth: DebugDepth,
    ) {
        let Some(axis) = (b - a).try_normalize() else {
            self.wire_sphere(a, radius, color, depth);
            return;
        };
        let side = any_perpendicular(axis);
        let other = axis.cross(side);
        let (half, full) = (core::f32::consts::PI, core::f32::consts::TAU);
        self.arc(a, side, other, radius, 0.0, full, color, depth);
        self.arc(b, side, other, radius, 0.0, full, color, depth);
        for direction in [side, other] {
            self.line(a + direction * radius, b + direction * radius, color, depth);
            self.line(a - direction * radius, b - direction * radius, color, depth);
            self.arc(b, direction, axis, radius, 0.0, half, color, depth);
            self.arc(a, direction, -axis, radius, 0.0, half, color, depth);
        }
    }

    /// The edges of a view volume, from the inverse of its view-projection matrix.
    pub fn wire_frustum(
        &mut self,
        inverse_view_projection: Mat4,
        color: [f32; 4],
        depth: DebugDepth,
    ) {
        let far_is_infinite = inverse_view_projection
            .transform(renew_math::Vec4::new(0.0, 0.0, 0.0, 1.0))
            .w
            .abs()
            < 1.0e-6;
        let far_depth = if far_is_infinite { 1.0e-4 } else { 0.0 };
        let corner = |index: u32| {
            let ndc = Vec3::new(
                if index & 1 == 0 { -1.0 } else { 1.0 },
                if index & 2 == 0 { -1.0 } else { 1.0 },
                if index & 4 == 0 { 1.0 } else { far_depth },
            );
            project_point(&inverse_view_projection, ndc)
        };
        self.box_edges(&corner, color, depth);
    }

    /// An arrow from `from` to `to` with a head `head` metres long.
    pub fn arrow(&mut self, from: Vec3, to: Vec3, head: f32, color: [f32; 4], depth: DebugDepth) {
        self.line(from, to, color, depth);
        let span = to - from;
        let length = span.length();
        let Some(axis) = span.try_normalize() else {
            return;
        };
        let head = head.clamp(0.0, length);
        let side = any_perpendicular(axis);
        let other = axis.cross(side);
        let base = to - axis * head;
        for direction in [side, -side, other, -other] {
            self.line(to, base + direction * (head * 0.35), color, depth);
        }
    }

    /// The three axes of `transform`, `size` metres long: X red, Y green, Z blue.
    pub fn axes(&mut self, transform: Mat4, size: f32, depth: DebugDepth) {
        let origin = transform.transform_point(Vec3::ZERO);
        let colors = [
            [1.0, 0.1, 0.1, 1.0],
            [0.1, 1.0, 0.1, 1.0],
            [0.15, 0.3, 1.0, 1.0],
        ];
        for (axis, color) in [Vec3::X, Vec3::Y, Vec3::Z].into_iter().zip(colors) {
            let direction = transform.transform_vector(axis).normalize();
            self.line(origin, origin + direction * size, color, depth);
        }
    }

    /// A square grid of `cells` × `cells` cells (at most 1024 a side) on
    /// the local XZ plane of `transform`, centred on its origin.
    pub fn grid(
        &mut self,
        transform: Mat4,
        cells: u32,
        cell_size: f32,
        color: [f32; 4],
        depth: DebugDepth,
    ) {
        // Bounded: a grid is a visual aid, not a way to ask for billions of lines.
        let cells = cells.clamp(1, MAX_GRID_CELLS);
        #[expect(clippy::cast_precision_loss, reason = "a grid has few cells")]
        let half = cells as f32 * cell_size * 0.5;
        for step in 0..=cells {
            #[expect(clippy::cast_precision_loss, reason = "a grid has few cells")]
            let at = step as f32 * cell_size - half;
            self.line(
                transform.transform_point(Vec3::new(at, 0.0, -half)),
                transform.transform_point(Vec3::new(at, 0.0, half)),
                color,
                depth,
            );
            self.line(
                transform.transform_point(Vec3::new(-half, 0.0, at)),
                transform.transform_point(Vec3::new(half, 0.0, at)),
                color,
                depth,
            );
        }
    }

    /// Three axis-aligned lines of total length `size` crossing at `center`.
    pub fn cross(&mut self, center: Vec3, size: f32, color: [f32; 4], depth: DebugDepth) {
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            self.line(
                center - axis * (size * 0.5),
                center + axis * (size * 0.5),
                color,
                depth,
            );
        }
    }

    /// A cone from `apex` along `direction`: its base circle and four side lines.
    pub fn cone(
        &mut self,
        apex: Vec3,
        direction: Vec3,
        length: f32,
        half_angle: f32,
        color: [f32; 4],
        depth: DebugDepth,
    ) {
        let Some(axis) = direction.try_normalize() else {
            return;
        };
        let radius = length * half_angle.clamp(0.0, 1.55).tan();
        let base = apex + axis * length;
        let side = any_perpendicular(axis);
        let other = axis.cross(side);
        self.arc(
            base,
            side,
            other,
            radius,
            0.0,
            core::f32::consts::TAU,
            color,
            depth,
        );
        for direction in [side, -side, other, -other] {
            self.line(apex, base + direction * radius, color, depth);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHITE: [f32; 4] = [1.0; 4];

    #[test]
    fn shapes_emit_the_lines_they_are_made_of() {
        let mut draw = DebugDraw::new();
        draw.wire_box(
            Mat4::IDENTITY,
            Vec3::new(1.0, 2.0, 3.0),
            WHITE,
            DebugDepth::Tested,
        );
        assert_eq!(draw.lines(DebugDepth::Tested).len(), 12);
        draw.grid(Mat4::IDENTITY, 4, 1.0, WHITE, DebugDepth::Overlay);
        assert_eq!(draw.lines(DebugDepth::Overlay).len(), 10);
        let capacity = draw.tested.capacity();
        draw.clear();
        assert!(draw.is_empty());
        assert_eq!(draw.tested.capacity(), capacity);
    }

    #[test]
    fn shapes_with_hostile_numbers_stay_bounded() {
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            -1.0,
            0.0,
            1.0e30,
            f32::MAX,
        ];
        let mut draw = DebugDraw::new();
        for a in bad {
            for b in bad {
                let p = Vec3::new(a, b, a);
                let q = Vec3::new(b, a, 1.0);
                let colour = [a, b, a, b];
                let matrix = Mat4::from_translation(p) * Mat4::from_scale(q);
                draw.set_line_width(a);
                draw.line(p, q, colour, DebugDepth::Tested);
                draw.polyline(&[p, q, p], true, colour, DebugDepth::Overlay);
                draw.wire_box(matrix, q, colour, DebugDepth::Tested);
                draw.wire_sphere(p, b, colour, DebugDepth::Tested);
                draw.circle(p, q, a, colour, DebugDepth::Tested);
                draw.wire_capsule(p, q, b, colour, DebugDepth::Tested);
                draw.wire_frustum(matrix, colour, DebugDepth::Tested);
                draw.arrow(p, q, a, colour, DebugDepth::Overlay);
                draw.axes(matrix, b, DebugDepth::Tested);
                draw.grid(matrix, u32::MAX, a, colour, DebugDepth::Overlay);
                draw.cross(p, b, colour, DebugDepth::Tested);
                draw.cone(p, q, a, b, colour, DebugDepth::Tested);
                // Every shape is a bounded number of segments whatever it was given.
                let lines =
                    draw.lines(DebugDepth::Tested).len() + draw.lines(DebugDepth::Overlay).len();
                assert!(
                    lines < 4 * (MAX_GRID_CELLS as usize + 1),
                    "{a} {b}: {lines} lines"
                );
                draw.clear();
            }
        }
    }

    #[test]
    fn a_polyline_closes_only_when_asked_and_only_around_an_area() {
        let (a, b, c) = (Vec3::ZERO, Vec3::X, Vec3::Y);
        let mut draw = DebugDraw::new();
        draw.polyline(&[a, b, c], false, WHITE, DebugDepth::Tested);
        assert_eq!(draw.lines(DebugDepth::Tested).len(), 2);
        draw.clear();
        draw.polyline(&[a, b, c], true, WHITE, DebugDepth::Tested);
        let lines = draw.lines(DebugDepth::Tested);
        assert_eq!(lines.len(), 3);
        // The closing segment runs from the last point back to the first.
        assert_eq!(&lines[2][..3], &[0.0, 1.0, 0.0]);
        assert_eq!(&lines[2][4..7], &[0.0, 0.0, 0.0]);
        draw.clear();
        // Two points: closing would retrace the one segment.
        draw.polyline(&[a, b], true, WHITE, DebugDepth::Tested);
        assert_eq!(draw.lines(DebugDepth::Tested).len(), 1);
    }

    #[test]
    fn an_axis_aligned_box_is_its_twelve_edges() {
        let mut draw = DebugDraw::new();
        let (low, high) = (Vec3::new(-1.0, 0.0, 2.0), Vec3::new(3.0, 1.0, 4.0));
        draw.wire_aabb(Aabb3::new(low, high), WHITE, DebugDepth::Overlay);
        let lines = draw.lines(DebugDepth::Overlay);
        assert_eq!(lines.len(), 12);
        let corner = |v: f32, low: f32, high: f32| {
            v.to_bits() == low.to_bits() || v.to_bits() == high.to_bits()
        };
        let mut total = 0.0;
        for line in lines {
            for at in [0, 4] {
                assert!(corner(line[at], low.x, high.x), "{line:?}");
                assert!(corner(line[at + 1], low.y, high.y), "{line:?}");
                assert!(corner(line[at + 2], low.z, high.z), "{line:?}");
            }
            let a = Vec3::new(line[0], line[1], line[2]);
            let b = Vec3::new(line[4], line[5], line[6]);
            total += (b - a).length();
        }
        // Four edges along each axis: 4 * (4 + 1 + 2).
        assert!((total - 28.0).abs() < 1.0e-5, "{total}");
    }

    #[test]
    fn sphere_points_sit_on_the_sphere() {
        let mut draw = DebugDraw::new();
        let center = Vec3::new(1.0, 2.0, 3.0);
        draw.wire_sphere(center, 2.5, WHITE, DebugDepth::Tested);
        assert_eq!(draw.lines(DebugDepth::Tested).len(), 96);
        for line in draw.lines(DebugDepth::Tested) {
            let a = Vec3::new(line[0], line[1], line[2]);
            assert!(((a - center).length() - 2.5).abs() < 1.0e-4);
        }
    }
}
