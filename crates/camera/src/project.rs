//! Between the world and the screen: projecting points to pixels,
//! turning pixels into picking rays, culling volumes, and viewport
//! rectangles.
//!
//! Screen space here is pixels with the origin at the top-left and
//! `y` growing downward — the same way clip `y` points — and a viewport
//! is a [`Rect`] in those pixels. Normalised device coordinates are
//! clip coordinates after the divide: `x` and `y` in `[-1, 1]`, depth
//! in `[0, 1]` reversed (1 at the near plane).

use renew_math::{Frustum, Mat4, Ray, Rect, Vec2, Vec3, clamp01};

use crate::smooth::{rotate_about, sane_fov, unit_or};
use crate::{Camera, LightCamera, Projection, Shot, View};

/// A pixel position inside `viewport` as normalised device `x`, `y`.
#[must_use]
pub fn pixel_to_ndc(viewport: Rect, pixel: Vec2) -> Vec2 {
    let size = viewport.size();
    Vec2::new(
        if size.x > 0.0 {
            (pixel.x - viewport.min.x) / size.x * 2.0 - 1.0
        } else {
            0.0
        },
        if size.y > 0.0 {
            (pixel.y - viewport.min.y) / size.y * 2.0 - 1.0
        } else {
            0.0
        },
    )
}

/// Normalised device `x`, `y` as a pixel position inside `viewport`.
#[must_use]
pub fn ndc_to_pixel(viewport: Rect, ndc: Vec2) -> Vec2 {
    let size = viewport.size();
    Vec2::new(
        viewport.min.x + (ndc.x * 0.5 + 0.5) * size.x,
        viewport.min.y + (ndc.y * 0.5 + 0.5) * size.y,
    )
}

/// Width over height of a viewport; 1 when it has no area or its
/// size is not finite.
#[must_use]
pub fn viewport_aspect(viewport: Rect) -> f32 {
    let size = viewport.size();
    let ratio = size.x / size.y;
    if size.x > 0.0 && size.y > 0.0 && ratio > 0.0 && ratio.is_finite() {
        ratio
    } else {
        1.0
    }
}

/// The largest rectangle of `aspect` (width over height) centred in
/// `container` — the picture area when bars fill the rest. A
/// non-positive aspect returns the container.
#[must_use]
pub fn letterbox(container: Rect, aspect: f32) -> Rect {
    if aspect > 0.0 && aspect.is_finite() {
        container.fit_aspect(aspect)
    } else {
        container
    }
}

/// The viewport of player `index` when `count` players share
/// `container`, with `gap` pixels between neighbours.
///
/// One player gets everything; two split side by side when the
/// container is wide and one above the other when it is tall; more
/// fill a grid, row by row from the top-left. An out-of-range index
/// returns an empty rectangle at the container's corner.
#[must_use]
pub fn split_screen(container: Rect, count: usize, index: usize, gap: f32) -> Rect {
    if count == 0 || index >= count {
        return Rect::from_min_max(container.min, container.min);
    }
    let size = container.size();
    let (columns, rows) = match count {
        1 => (1, 1),
        2 if size.x >= size.y => (2, 1),
        2 => (1, 2),
        _ => {
            // The smallest square grid that holds everyone.
            let root = count.isqrt();
            let columns = if root * root < count { root + 1 } else { root };
            (columns, count.div_ceil(columns))
        }
    };
    grid_cell(
        container,
        columns,
        rows,
        index % columns,
        index / columns,
        gap,
    )
}

/// Cell (`column`, `row`) of a `columns` by `rows` grid over
/// `container`, with `gap` pixels between cells.
#[must_use]
pub fn grid_cell(
    container: Rect,
    columns: usize,
    rows: usize,
    column: usize,
    row: usize,
    gap: f32,
) -> Rect {
    let columns = columns.max(1);
    let rows = rows.max(1);
    let size = container.size();
    #[allow(clippy::cast_precision_loss, reason = "grid dimensions are tiny")]
    let (wide, tall, across, down) = (columns as f32, rows as f32, column as f32, row as f32);
    let gap = gap.max(0.0);
    let cell_width = ((size.x - gap * (wide - 1.0)) / wide).max(0.0);
    let cell_height = ((size.y - gap * (tall - 1.0)) / tall).max(0.0);
    Rect::from_xywh(
        container.min.x + across * (cell_width + gap),
        container.min.y + down * (cell_height + gap),
        cell_width,
        cell_height,
    )
}

/// The horizontal field of view of a lens with vertical field of view
/// `fov_y` on a picture of the given aspect (width over height).
#[must_use]
pub fn fov_x_from_y(fov_y: f32, aspect: f32) -> f32 {
    2.0 * ((fov_y * 0.5).tan() * aspect).atan()
}

/// The vertical field of view that gives a horizontal field of view of
/// `fov_x` on a picture of the given aspect.
#[must_use]
pub fn fov_y_from_x(fov_x: f32, aspect: f32) -> f32 {
    2.0 * ((fov_x * 0.5).tan() / aspect.max(1.0e-6)).atan()
}

/// The vertical field of view to use on a picture of `aspect` so that
/// a lens designed as `fov_y` at `design_aspect` never shows *less*:
/// on a wider picture the vertical angle is kept and the sides gain
/// (the usual behaviour); on a narrower one the horizontal angle is
/// kept and the vertical angle grows, so nothing designed to be in
/// frame is cut off on a tall screen.
#[must_use]
pub fn fov_y_for_aspect(fov_y: f32, design_aspect: f32, aspect: f32) -> f32 {
    if aspect >= design_aspect {
        fov_y
    } else {
        fov_y_from_x(fov_x_from_y(fov_y, design_aspect), aspect)
    }
}

/// The vertical field of view of a lens of `focal_length` in front of
/// a sensor `sensor_height` tall (same unit, usually millimetres: a
/// 35 mm lens on a 24 mm tall sensor is about 37.8°).
#[must_use]
pub fn fov_y_from_focal_length(focal_length: f32, sensor_height: f32) -> f32 {
    2.0 * (0.5 * sensor_height / focal_length.max(1.0e-6)).atan()
}

/// The distance from which a sphere of `radius` exactly fits a lens of
/// vertical field of view `fov_y` on a picture of the given aspect —
/// limited by whichever of the vertical and horizontal angles is
/// narrower.
#[must_use]
pub fn fit_distance(radius: f32, fov_y: f32, aspect: f32) -> f32 {
    let half_vertical = sane_fov(fov_y) * 0.5;
    let half_horizontal = (half_vertical.tan() * aspect.max(1.0e-3)).atan();
    radius.max(0.0) / half_vertical.min(half_horizontal).sin()
}

/// Where to aim and how far back to stand so that every one of
/// `points` is in the picture: the centre of their bounding box and
/// the distance that fits their bounding sphere, grown by `margin`
/// world units. `None` for no points. Framing a group of subjects —
/// all the players, a selection — is this plus a rig aimed at the
/// centre.
#[must_use]
pub fn frame_points(points: &[Vec3], fov_y: f32, aspect: f32, margin: f32) -> Option<(Vec3, f32)> {
    let first = *points.first()?;
    let (mut low, mut high) = (first, first);
    for point in points {
        low = low.min(*point);
        high = high.max(*point);
    }
    let centre = (low + high) * 0.5;
    let mut radius = 0.0f32;
    for point in points {
        radius = radius.max((*point - centre).length());
    }
    Some((
        centre,
        fit_distance(radius + margin.max(0.0), fov_y, aspect),
    ))
}

/// Which edge of the safe zone an axis is being held against in
/// [`keep_in_view`]: decided the first time that axis is found outside
/// and kept from then on. A turn about one axis moves the other
/// coordinate a little, and later passes drive the held edge back to
/// exactly the limit.
#[derive(Clone, Copy, PartialEq)]
enum Hold {
    Free,
    High,
    Low,
    Centre,
}

/// Turns a view, as little as possible, so that every one of `points`
/// lies inside a safe zone of the picture.
///
/// `safe` is the zone's half-size as a fraction of the picture's
/// half-size per axis: `(0.8, 0.7)` keeps the points out of the outer
/// 20% of the width and 30% of the height. The eye does not move; the
/// line of sight yaws and pitches about it. A set of points too large
/// for the zone is centred in it. Points behind the eye are ignored,
/// and a view that already satisfies the rule is returned unchanged.
///
/// This is the hard framing rule on top of a soft rig: whatever the
/// lag and the look-ahead did this frame, the subject's body (say the
/// eight corners of its bounds) stays on screen.
#[must_use]
pub fn keep_in_view(view: View, fov_y: f32, aspect: f32, points: &[Vec3], safe: Vec2) -> View {
    let half_height = (sane_fov(fov_y) * 0.5).tan();
    let aspect = if aspect > 0.0 && aspect.is_finite() {
        aspect
    } else {
        1.0
    };
    let half_width = half_height * aspect;
    // A safe fraction that is not a number keeps nothing in view.
    let limit_x = (clamp01(safe.x) * half_width).atan();
    let limit_y = (clamp01(safe.y) * half_height).atan();
    let reach = (view.target - view.eye).length().max(1.0e-3);
    let limits = [limit_x, limit_y];
    let mut holds = [Hold::Free; 2];
    let mut result = view;
    for _ in 0..5 {
        let (right, up, forward) = result.axes();
        let mut low = [f32::INFINITY; 2];
        let mut high = [f32::NEG_INFINITY; 2];
        for point in points {
            let offset = *point - result.eye;
            let depth = offset.dot(forward);
            if depth <= 1.0e-4 {
                continue;
            }
            let angles = [offset.dot(right).atan2(depth), offset.dot(up).atan2(depth)];
            for axis in 0..2 {
                low[axis] = low[axis].min(angles[axis]);
                high[axis] = high[axis].max(angles[axis]);
            }
        }
        if low[0] > high[0] {
            // Nothing in front of the eye to frame.
            break;
        }
        let mut turn = [0.0f32; 2];
        for axis in 0..2 {
            let (low, high, limit) = (low[axis], high[axis], limits[axis]);
            if holds[axis] == Hold::Free {
                holds[axis] = if high - low > 2.0 * limit {
                    Hold::Centre
                } else if high > limit {
                    Hold::High
                } else if low < -limit {
                    Hold::Low
                } else {
                    Hold::Free
                };
            }
            turn[axis] = match holds[axis] {
                Hold::Free => 0.0,
                Hold::High => high - limit,
                Hold::Low => low + limit,
                Hold::Centre => f32::midpoint(low, high),
            };
        }
        if turn[0].abs() < 1.0e-5 && turn[1].abs() < 1.0e-5 {
            break;
        }
        let turned = rotate_about(forward, up, turn[0]);
        let turned = rotate_about(turned, right, -turn[1]);
        result = View::look_at(result.eye, result.eye + unit_or(turned, forward) * reach);
    }
    result
}

/// What the projection helpers need to know about a perspective
/// camera: where the eye is, its screen axes — roll included — and the
/// lens. One implementation serves [`Camera`], which cannot roll, and
/// [`ShotCamera`], which can.
#[derive(Clone, Copy)]
struct Optics {
    eye: Vec3,
    right: Vec3,
    up: Vec3,
    forward: Vec3,
    /// Half the picture's width at unit distance.
    half_width: f32,
    /// Half the picture's height at unit distance.
    half_height: f32,
    near: f32,
}

impl Optics {
    fn new(eye: Vec3, axes: (Vec3, Vec3, Vec3), fov_y: f32, aspect: f32, near: f32) -> Self {
        let half_height = (fov_y * 0.5).tan();
        Self {
            eye,
            right: axes.0,
            up: axes.1,
            forward: axes.2,
            half_width: half_height * aspect,
            half_height,
            near,
        }
    }

    /// The (unnormalised) line of sight through normalised device `x`,
    /// `y`, with a unit component along forward. Clip `y` points down.
    fn through(&self, ndc: Vec2) -> Vec3 {
        self.forward + self.right * (ndc.x * self.half_width) - self.up * (ndc.y * self.half_height)
    }

    fn ray(&self, ndc: Vec2) -> Ray {
        let through = self.through(ndc);
        Ray {
            origin: self.eye + through * self.near,
            direction: unit_or(through, self.forward),
        }
    }

    fn point(&self, ndc: Vec2, distance: f32) -> Vec3 {
        self.eye + self.through(ndc) * distance
    }

    fn corners(&self, near: f32, far: f32) -> [Vec3; 8] {
        let mut corners = [Vec3::ZERO; 8];
        for (slot, corner) in corners.iter_mut().enumerate() {
            let distance = if slot < 4 { near } else { far };
            let x = if slot % 2 == 0 { -1.0 } else { 1.0 };
            let y = if slot % 4 < 2 { -1.0 } else { 1.0 };
            *corner = self.point(Vec2::new(x, y), distance);
        }
        corners
    }
}

/// A world point through a view-projection matrix, as normalised
/// device coordinates; `None` on or behind the eye plane.
fn project(view_projection: &Mat4, world: Vec3) -> Option<Vec3> {
    let clip = view_projection.transform(world.extend(1.0));
    if clip.w > 1.0e-6 {
        Some(Vec3::new(clip.x / clip.w, clip.y / clip.w, clip.z / clip.w))
    } else {
        None
    }
}

/// How many pixels tall something `world_size` tall appears at
/// `distance`, through a lens of vertical field of view `fov_y`.
fn size_on_screen(fov_y: f32, world_size: f32, distance: f32, viewport_height: f32) -> f32 {
    let visible = 2.0 * distance.max(1.0e-6) * (fov_y * 0.5).tan();
    world_size / visible * viewport_height
}

impl Camera {
    fn optics(&self) -> Optics {
        Optics::new(
            self.view.eye,
            self.view.axes(),
            self.projection.fov_y_radians,
            self.projection.aspect,
            self.projection.near,
        )
    }

    /// A world point in normalised device coordinates: `x` right, `y`
    /// down, `z` the reversed depth. `None` for a point on or behind
    /// the eye plane, which has no place on the screen.
    #[must_use]
    pub fn world_to_ndc(&self, world: Vec3) -> Option<Vec3> {
        project(&self.view_projection(), world)
    }

    /// A world point as a pixel position in `viewport` (`x`, `y`) with
    /// its reversed depth in `z`. `None` behind the eye. Points outside
    /// the frustum still project — off-screen coordinates are what an
    /// edge-of-screen indicator needs — so test the result against the
    /// viewport when visibility matters.
    #[must_use]
    pub fn world_to_screen(&self, viewport: Rect, world: Vec3) -> Option<Vec3> {
        let ndc = self.world_to_ndc(world)?;
        let pixel = ndc_to_pixel(viewport, Vec2::new(ndc.x, ndc.y));
        Some(Vec3::new(pixel.x, pixel.y, ndc.z))
    }

    /// The ray through normalised device `x`, `y`: it starts on the
    /// near plane and points away from the eye.
    #[must_use]
    pub fn ndc_to_ray(&self, ndc: Vec2) -> Ray {
        self.optics().ray(ndc)
    }

    /// The picking ray through a pixel of `viewport`.
    #[must_use]
    pub fn screen_to_ray(&self, viewport: Rect, pixel: Vec2) -> Ray {
        self.ndc_to_ray(pixel_to_ndc(viewport, pixel))
    }

    /// The world point seen at a pixel, `distance` in front of the eye
    /// plane (measured along the line of sight, as depth is).
    #[must_use]
    pub fn screen_to_world(&self, viewport: Rect, pixel: Vec2, distance: f32) -> Vec3 {
        self.optics().point(pixel_to_ndc(viewport, pixel), distance)
    }

    /// The six planes bounding what this camera sees, normals inward.
    #[must_use]
    pub fn frustum(&self) -> Frustum {
        Frustum::from_view_projection(&self.view_projection())
    }

    /// The eight corners of the slice of the view volume between two
    /// distances in front of the eye: top-left, top-right, bottom-left,
    /// bottom-right at `near`, then the same at `far` (the order of the
    /// clip corners `(-1,-1)`, `(1,-1)`, `(-1,1)`, `(1,1)`).
    #[must_use]
    pub fn frustum_corners(&self, near: f32, far: f32) -> [Vec3; 8] {
        self.optics().corners(near, far)
    }

    /// How many pixels tall an object `world_size` units tall appears
    /// at `distance` in front of the eye, on a viewport
    /// `viewport_height` pixels tall — for level-of-detail and
    /// screen-space sizing decisions.
    #[must_use]
    pub fn projected_size(&self, world_size: f32, distance: f32, viewport_height: f32) -> f32 {
        size_on_screen(
            self.projection.fov_y_radians,
            world_size,
            distance,
            viewport_height,
        )
    }
}

/// A [`Shot`] with its lens completed: everything needed to draw, pick
/// and cull with exactly the picture the shot describes — **roll
/// included**.
///
/// [`Camera`] cannot carry a roll, so its helpers are right only for a
/// level picture. A shot that has been shaken, or carries a head bob's
/// roll, must be projected and picked through this type, or markers
/// swim against the scene and clicks land on the neighbour. Made with
/// [`Shot::with_lens`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShotCamera {
    /// The pose and field of view.
    pub shot: Shot,
    /// Width over height of the picture.
    pub aspect: f32,
    /// Nearest visible distance.
    pub near: f32,
    /// Furthest visible distance.
    pub far: f32,
}

impl ShotCamera {
    fn optics(&self) -> Optics {
        let projection = self.projection();
        Optics::new(
            self.shot.view.eye,
            self.shot.axes(),
            projection.fov_y_radians,
            projection.aspect,
            projection.near,
        )
    }

    /// The perspective projection (with the field of view, aspect and
    /// planes made safe as [`Shot::projection`] describes).
    #[must_use]
    pub fn projection(&self) -> Projection {
        self.shot.projection(self.aspect, self.near, self.far)
    }

    /// The view-projection matrix, roll included.
    #[must_use]
    pub fn view_projection(&self) -> Mat4 {
        self.projection().matrix() * self.shot.matrix()
    }

    /// The four columns of the view-projection, in the column-major
    /// order a GPU-facing pack type takes.
    #[must_use]
    pub fn columns(&self) -> [[f32; 4]; 4] {
        self.view_projection()
            .cols
            .map(|column| [column.x, column.y, column.z, column.w])
    }

    /// The `(view, projection)` pair in the maths crate's convention;
    /// see [`Shot::matrices`].
    #[must_use]
    pub fn matrices(&self) -> (Mat4, Mat4) {
        self.shot.matrices(self.aspect, self.near, self.far)
    }

    /// A world point in normalised device coordinates: `x` right, `y`
    /// down, `z` the reversed depth. `None` on or behind the eye plane.
    #[must_use]
    pub fn world_to_ndc(&self, world: Vec3) -> Option<Vec3> {
        project(&self.view_projection(), world)
    }

    /// A world point as a pixel position in `viewport` (`x`, `y`) with
    /// its reversed depth in `z`: where the point is actually drawn.
    /// `None` behind the eye.
    #[must_use]
    pub fn world_to_screen(&self, viewport: Rect, world: Vec3) -> Option<Vec3> {
        let ndc = self.world_to_ndc(world)?;
        let pixel = ndc_to_pixel(viewport, Vec2::new(ndc.x, ndc.y));
        Some(Vec3::new(pixel.x, pixel.y, ndc.z))
    }

    /// The ray through normalised device `x`, `y`, starting on the
    /// near plane.
    #[must_use]
    pub fn ndc_to_ray(&self, ndc: Vec2) -> Ray {
        self.optics().ray(ndc)
    }

    /// The picking ray through a pixel of `viewport`: it passes through
    /// whatever is drawn at that pixel.
    #[must_use]
    pub fn screen_to_ray(&self, viewport: Rect, pixel: Vec2) -> Ray {
        self.ndc_to_ray(pixel_to_ndc(viewport, pixel))
    }

    /// The world point seen at a pixel, `distance` in front of the eye
    /// plane.
    #[must_use]
    pub fn screen_to_world(&self, viewport: Rect, pixel: Vec2, distance: f32) -> Vec3 {
        self.optics().point(pixel_to_ndc(viewport, pixel), distance)
    }

    /// The six planes bounding what is seen, normals inward.
    #[must_use]
    pub fn frustum(&self) -> Frustum {
        Frustum::from_view_projection(&self.view_projection())
    }

    /// The eight corners of the slice of the view volume between two
    /// distances in front of the eye, in the order of
    /// [`Camera::frustum_corners`].
    #[must_use]
    pub fn frustum_corners(&self, near: f32, far: f32) -> [Vec3; 8] {
        self.optics().corners(near, far)
    }

    /// How many pixels tall an object `world_size` units tall appears
    /// at `distance` in front of the eye, on a viewport
    /// `viewport_height` pixels tall.
    #[must_use]
    pub fn projected_size(&self, world_size: f32, distance: f32, viewport_height: f32) -> f32 {
        size_on_screen(
            self.projection().fov_y_radians,
            world_size,
            distance,
            viewport_height,
        )
    }
}

impl LightCamera {
    /// A world point in normalised device coordinates. An orthographic
    /// projection has no eye plane, so every point projects.
    #[must_use]
    pub fn world_to_ndc(&self, world: Vec3) -> Vec3 {
        self.view_projection().transform_point(world)
    }

    /// A world point as a pixel position in `viewport` (`x`, `y`) with
    /// its reversed depth in `z`.
    #[must_use]
    pub fn world_to_screen(&self, viewport: Rect, world: Vec3) -> Vec3 {
        let ndc = self.world_to_ndc(world);
        let pixel = ndc_to_pixel(viewport, Vec2::new(ndc.x, ndc.y));
        Vec3::new(pixel.x, pixel.y, ndc.z)
    }

    /// The ray through normalised device `x`, `y`: parallel to the
    /// line of sight, starting on the near plane.
    #[must_use]
    pub fn ndc_to_ray(&self, ndc: Vec2) -> Ray {
        let (right, up, forward) = self.view.axes();
        Ray {
            origin: self.view.eye + right * (ndc.x * self.projection.half_width)
                - up * (ndc.y * self.projection.half_height)
                + forward * self.projection.near,
            direction: forward,
        }
    }

    /// The picking ray through a pixel of `viewport`.
    #[must_use]
    pub fn screen_to_ray(&self, viewport: Rect, pixel: Vec2) -> Ray {
        self.ndc_to_ray(pixel_to_ndc(viewport, pixel))
    }

    /// The six planes bounding the box this camera sees, normals
    /// inward.
    #[must_use]
    pub fn frustum(&self) -> Frustum {
        Frustum::from_view_projection(&self.view_projection())
    }

    /// The matrix from world space to shadow-map texture space: `x`,
    /// `y` in `[0, 1]` with `(0, 0)` at the top-left texel, `z` the
    /// reversed depth to compare against.
    #[must_use]
    pub fn texture_matrix(&self) -> renew_math::Mat4 {
        use renew_math::{Mat4, Vec4};
        let bias = Mat4::from_cols(
            Vec4::new(0.5, 0.0, 0.0, 0.0),
            Vec4::new(0.0, 0.5, 0.0, 0.0),
            Vec4::new(0.0, 0.0, 1.0, 0.0),
            Vec4::new(0.5, 0.5, 0.0, 1.0),
        );
        bias * self.view_projection()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Orthographic, Projection, View};

    fn camera() -> Camera {
        Camera {
            view: View::look_at(Vec3::ZERO, Vec3::new(0.0, 0.0, 10.0)),
            projection: Projection::perspective(core::f32::consts::FRAC_PI_2, 1.0, 0.1, 100.0),
        }
    }

    fn viewport() -> Rect {
        Rect::from_xywh(0.0, 0.0, 100.0, 100.0)
    }

    #[test]
    fn a_picking_ray_goes_through_its_pixel() {
        let camera = camera();
        let centre = camera.screen_to_ray(viewport(), Vec2::new(50.0, 50.0));
        assert!((centre.direction - Vec3::new(0.0, 0.0, 1.0)).length() < 1e-6);
        assert!((centre.origin - Vec3::new(0.0, 0.0, 0.1)).length() < 1e-6);
        // A 90° lens: the right edge is 45° off axis, toward +X; the
        // top edge is 45° up.
        let diagonal = core::f32::consts::FRAC_1_SQRT_2;
        let right = camera.screen_to_ray(viewport(), Vec2::new(100.0, 50.0));
        assert!((right.direction - Vec3::new(diagonal, 0.0, diagonal)).length() < 1e-5);
        let top = camera.screen_to_ray(viewport(), Vec2::new(50.0, 0.0));
        assert!((top.direction - Vec3::new(0.0, diagonal, diagonal)).length() < 1e-5);
    }

    #[test]
    fn projecting_and_picking_are_inverse() {
        let camera = Camera {
            view: View::look_at(Vec3::new(3.0, 4.0, -2.0), Vec3::new(-1.0, 0.5, 6.0)),
            projection: Projection::perspective(1.1, 16.0 / 9.0, 0.2, 300.0),
        };
        let viewport = Rect::from_xywh(40.0, 20.0, 1280.0, 720.0);
        for point in [
            Vec3::new(0.0, 0.0, 5.0),
            Vec3::new(-4.0, 3.0, 9.0),
            Vec3::new(1.5, -2.0, 2.0),
        ] {
            let screen = camera.world_to_screen(viewport, point).unwrap();
            assert!((0.0..=1.0).contains(&screen.z), "depth {}", screen.z);
            let ray = camera.screen_to_ray(viewport, Vec2::new(screen.x, screen.y));
            let along = (point - ray.origin).dot(ray.direction);
            let miss = (ray.origin + ray.direction * along - point).length();
            assert!(miss < 1e-3, "ray misses {point:?} by {miss}");
            let depth = (point - camera.view.eye).dot(camera.view.axes().2);
            let back = camera.screen_to_world(viewport, Vec2::new(screen.x, screen.y), depth);
            assert!((back - point).length() < 1e-3);
        }
        assert!(camera.world_to_ndc(Vec3::new(10.0, 10.0, -20.0)).is_none());
    }

    #[test]
    fn the_frustum_and_its_corners_agree() {
        let camera = camera();
        let frustum = camera.frustum();
        assert!(frustum.contains_point(Vec3::new(0.0, 0.0, 5.0)));
        assert!(!frustum.contains_point(Vec3::new(0.0, 0.0, -5.0)));
        assert!(!frustum.contains_point(Vec3::new(20.0, 0.0, 5.0)));
        let corners = camera.frustum_corners(1.0, 10.0);
        // Top-left near corner: screen left is -X, screen top is +Y.
        assert!((corners[0] - Vec3::new(-1.0, 1.0, 1.0)).length() < 1e-5);
        assert!((corners[7] - Vec3::new(10.0, -10.0, 10.0)).length() < 1e-4);
        for corner in corners {
            let ndc = camera.world_to_ndc(corner).unwrap();
            assert!((ndc.x.abs() - 1.0).abs() < 1e-4 && (ndc.y.abs() - 1.0).abs() < 1e-4);
        }
        let top_left = camera.world_to_ndc(corners[0]).unwrap();
        assert!(top_left.x < 0.0 && top_left.y < 0.0);
    }

    #[test]
    fn an_orthographic_camera_projects_and_picks_in_parallel() {
        let light = LightCamera {
            view: View::look_at(Vec3::new(0.0, 10.0, 0.0), Vec3::ZERO),
            projection: Orthographic::new(8.0, 4.0, 1.0, 21.0),
        };
        let point = Vec3::new(2.0, 3.0, -1.0);
        let screen = light.world_to_screen(viewport(), point);
        let ray = light.screen_to_ray(viewport(), Vec2::new(screen.x, screen.y));
        assert!((ray.direction - Vec3::new(0.0, -1.0, 0.0)).length() < 1e-6);
        let along = (point - ray.origin).dot(ray.direction);
        assert!((ray.origin + ray.direction * along - point).length() < 1e-4);
        let uv = light.texture_matrix().transform_point(point);
        assert!((uv.x - screen.x / 100.0).abs() < 1e-5 && (uv.y - screen.y / 100.0).abs() < 1e-5);
    }

    #[test]
    fn framing_a_group_keeps_every_point_in_the_picture() {
        let points = [
            Vec3::new(-6.0, 0.0, 2.0),
            Vec3::new(9.0, 1.0, -3.0),
            Vec3::new(1.0, 4.0, 12.0),
        ];
        let (fov, aspect) = (0.9, 0.75);
        let (centre, distance) = frame_points(&points, fov, aspect, 0.5).unwrap();
        let direction = Vec3::new(0.3, -0.5, 0.8).normalize();
        let camera = Camera {
            view: View::look_at(centre - direction * distance, centre),
            projection: Projection::perspective(fov, aspect, 0.1, 500.0),
        };
        for point in points {
            let ndc = camera.world_to_ndc(point).unwrap();
            assert!(ndc.x.abs() < 1.0 && ndc.y.abs() < 1.0, "{ndc:?}");
        }
        // A sphere seen through a square 90° lens fits from √2 radii.
        assert!((fit_distance(1.0, core::f32::consts::FRAC_PI_2, 1.0) - 2f32.sqrt()).abs() < 1e-5);
        assert!(frame_points(&[], fov, aspect, 0.0).is_none());
    }

    #[test]
    fn the_safe_zone_turns_the_view_just_enough() {
        let view = View::look_at(Vec3::ZERO, Vec3::new(0.0, 0.0, 10.0));
        let fov = core::f32::consts::FRAC_PI_2;
        let lens = |view: View| Camera {
            view,
            projection: Projection::perspective(fov, 1.0, 0.1, 100.0),
        };
        // Already inside: untouched, to the bit.
        let inside = [Vec3::new(1.0, -1.0, 10.0)];
        assert_eq!(
            keep_in_view(view, fov, 1.0, &inside, Vec2::new(0.5, 0.5)),
            view
        );
        // At the right edge and above the top: brought to the zone's
        // corner, and no further.
        let outside = [Vec3::new(10.0, 12.0, 10.0)];
        let turned = keep_in_view(view, fov, 1.0, &outside, Vec2::new(0.5, 0.5));
        let ndc = lens(turned).world_to_ndc(outside[0]).unwrap();
        assert!(
            (ndc.x - 0.5).abs() < 2e-2 && (ndc.y + 0.5).abs() < 2e-2,
            "{ndc:?}"
        );
        assert!((turned.eye - view.eye).length() < 1e-6);
        // A body wider than the zone is centred.
        let wide = [Vec3::new(-2.0, 0.0, 10.0), Vec3::new(14.0, 0.0, 10.0)];
        let centred = keep_in_view(view, fov, 1.0, &wide, Vec2::new(0.3, 0.9));
        let left = lens(centred).world_to_ndc(wide[0]).unwrap();
        let right = lens(centred).world_to_ndc(wide[1]).unwrap();
        // Centred by angle: the two ends sit at equal and opposite angles.
        let angle = |ndc: Vec3| ndc.x.atan();
        assert!(
            (angle(left) + angle(right)).abs() < 1e-3,
            "{} {}",
            left.x,
            right.x
        );
    }

    #[test]
    fn field_of_view_conversions_agree() {
        let fov_y = 1.0;
        let aspect = 16.0 / 9.0;
        let fov_x = fov_x_from_y(fov_y, aspect);
        assert!((fov_y_from_x(fov_x, aspect) - fov_y).abs() < 1e-6);
        assert!(
            (fov_x_from_y(core::f32::consts::FRAC_PI_2, 1.0) - core::f32::consts::FRAC_PI_2).abs()
                < 1e-6
        );
        // Wider keeps the vertical angle; narrower keeps the horizontal.
        assert!((fov_y_for_aspect(fov_y, aspect, 21.0 / 9.0) - fov_y).abs() < 1e-6);
        let tall = fov_y_for_aspect(fov_y, aspect, 9.0 / 16.0);
        assert!(tall > fov_y && (fov_x_from_y(tall, 9.0 / 16.0) - fov_x).abs() < 1e-5);
        assert!((fov_y_from_focal_length(35.0, 24.0).to_degrees() - 37.85).abs() < 0.05);
    }

    #[test]
    fn hostile_numbers_never_panic_and_work_stays_bounded() {
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            0.0,
            -1.0,
            1.0e30,
        ];
        let sane = camera();
        for x in bad {
            for y in bad {
                let wild_rect = Rect::from_xywh(x, y, y, x);
                let pixel = Vec2::new(x, y);
                let point = Vec3::new(x, y, 1.0);
                let _ = (
                    pixel_to_ndc(wild_rect, pixel),
                    ndc_to_pixel(wild_rect, pixel),
                    viewport_aspect(wild_rect),
                    letterbox(wild_rect, x),
                    split_screen(wild_rect, usize::MAX, usize::MAX - 1, x),
                    split_screen(viewport(), 7, 3, x),
                    grid_cell(wild_rect, usize::MAX, 0, usize::MAX, 3, y),
                    fit_distance(x, y, x),
                    fov_x_from_y(x, y),
                    fov_y_from_x(x, y),
                    fov_y_for_aspect(x, y, x),
                    fov_y_from_focal_length(x, y),
                    frame_points(&[point, Vec3::ZERO], x, y, x),
                );
                assert!(viewport_aspect(wild_rect) > 0.0);
                // A finite camera asked a wild question.
                let _ = (
                    sane.world_to_ndc(point),
                    sane.world_to_screen(wild_rect, point),
                    sane.screen_to_ray(wild_rect, pixel),
                    sane.screen_to_world(viewport(), pixel, x),
                    sane.frustum_corners(x, y),
                    sane.projected_size(x, y, x),
                );
                // A wild camera asked a finite question.
                let wild = Camera {
                    view: View::look_at(point, Vec3::new(y, x, y)),
                    projection: Projection::perspective(x, y, x, y),
                };
                let _ = (
                    wild.world_to_screen(viewport(), Vec3::ZERO),
                    wild.screen_to_ray(viewport(), Vec2::new(50.0, 50.0)),
                    wild.frustum(),
                    wild.frustum_corners(1.0, 10.0),
                    wild.matrices(),
                );
                let light = LightCamera {
                    view: wild.view,
                    projection: Orthographic::new(x, y, x, y),
                };
                let _ = (
                    light.world_to_screen(viewport(), point),
                    light.screen_to_ray(wild_rect, pixel),
                    light.frustum(),
                    light.texture_matrix(),
                    light.matrices(),
                );
                // Framing: a bounded number of passes, whatever it is
                // given, and a sane view of sane points stays finite.
                let _ = keep_in_view(wild.view, x, y, &[point, Vec3::ZERO], pixel);
                let kept = keep_in_view(sane.view, 1.0, 1.0, &[Vec3::new(9.0, 9.0, 5.0)], pixel);
                assert!(kept.eye.is_finite() && kept.target.is_finite(), "{x} {y}");
            }
        }
    }

    #[test]
    fn viewports_split_and_letterbox() {
        let screen = Rect::from_xywh(0.0, 0.0, 1920.0, 1080.0);
        assert_eq!(split_screen(screen, 1, 0, 4.0), screen);
        let left = split_screen(screen, 2, 0, 4.0);
        let right = split_screen(screen, 2, 1, 4.0);
        assert!((left.width() - 958.0).abs() < 1e-3 && (right.min.x - 962.0).abs() < 1e-3);
        let fourth = split_screen(screen, 4, 3, 0.0);
        assert_eq!(fourth, Rect::from_xywh(960.0, 540.0, 960.0, 540.0));
        let third_of_three = split_screen(screen, 3, 2, 0.0);
        assert_eq!(third_of_three, Rect::from_xywh(0.0, 540.0, 960.0, 540.0));
        let boxed = letterbox(screen, 4.0 / 3.0);
        assert!((boxed.width() - 1440.0).abs() < 1e-3 && (boxed.min.x - 240.0).abs() < 1e-3);
        assert!((viewport_aspect(screen) - 16.0 / 9.0).abs() < 1e-6);
        let ndc = pixel_to_ndc(boxed, Vec2::new(240.0, 1080.0));
        assert!((ndc.x + 1.0).abs() < 1e-6 && (ndc.y - 1.0).abs() < 1e-6);
        assert!((ndc_to_pixel(boxed, ndc) - Vec2::new(240.0, 1080.0)).length() < 1e-3);
    }

    #[test]
    fn two_players_split_by_the_containers_shape() {
        let wide = Rect::from_min_max(Vec2::ZERO, Vec2::new(200.0, 100.0));
        let tall = Rect::from_min_max(Vec2::ZERO, Vec2::new(100.0, 200.0));
        let left = split_screen(wide, 2, 0, 0.0);
        let right = split_screen(wide, 2, 1, 0.0);
        assert_eq!(left.size(), Vec2::new(100.0, 100.0));
        assert_eq!(right.min, Vec2::new(100.0, 0.0));
        let top = split_screen(tall, 2, 0, 0.0);
        let bottom = split_screen(tall, 2, 1, 0.0);
        assert_eq!(top.size(), Vec2::new(100.0, 100.0));
        assert_eq!(bottom.min, Vec2::new(0.0, 100.0));
        // Nobody to draw: an empty rectangle at the corner.
        let none = split_screen(wide, 0, 0, 0.0);
        assert_eq!(none.size(), Vec2::ZERO);
        assert_eq!(none.min, wide.min);
    }
}
