//! Camera follow and camera shake: a [`Camera2d`] that tracks a target
//! and reacts to impacts.
//!
//! Pure arithmetic: no device, no clock (the caller passes `dt` in
//! seconds), no allocation. [`CameraFollow`] moves a camera after a
//! target with a dead zone, smoothing, look-ahead, world limits and a
//! smooth zoom. [`CameraShake`] adds a decaying, deterministic shake to
//! a copy of whatever camera is drawn, so the follow never sees it.

use renew_math::{Rect, Vec2, hash_combine, hash_to_unit, hash_u32, lerp};

use crate::Camera2d;

/// The fraction of the remaining gap an approach that halves the gap
/// every `half_life` seconds covers in `dt` seconds:
/// `1 - 0.5^(dt / half_life)`. A zero, negative or NaN half-life is
/// instant; a negative or NaN `dt` does not move.
fn approach(half_life: f32, dt: f32) -> f32 {
    if half_life.is_nan() || half_life <= 0.0 {
        return 1.0;
    }
    if dt.is_nan() || dt <= 0.0 {
        return 0.0;
    }
    1.0 - (-dt / half_life).exp2()
}

/// `a` moved toward `b` by the fraction `k`, per component, landing on
/// `b` exactly at `k = 1`.
fn toward(a: Vec2, b: Vec2, k: Vec2) -> Vec2 {
    Vec2::new(lerp(a.x, b.x, k.x), lerp(a.y, b.y, k.y))
}

/// Whether `zoom` is a usable camera zoom: positive and finite.
fn valid_zoom(zoom: f32) -> bool {
    zoom > 0.0 && zoom.is_finite()
}

/// Half the view's size in world units, unturned: `viewport / 2 / zoom`.
/// A camera with an unusable zoom sees a point.
fn half_view(camera: &Camera2d, viewport: Vec2) -> Vec2 {
    if valid_zoom(camera.zoom) {
        viewport * (0.5 / camera.zoom)
    } else {
        Vec2::ZERO
    }
}

/// `centre` kept at least `half` inside `[min, max]`, or the middle of
/// the range when the view is wider than it.
fn clamp_axis(centre: f32, half: f32, min: f32, max: f32) -> f32 {
    if max - min > 2.0 * half {
        centre.max(min + half).min(max - half)
    } else {
        min.midpoint(max)
    }
}

/// A drag margin brought into `0..=1`; NaN acts as zero.
fn margin(fraction: f32) -> f32 {
    if fraction.is_nan() {
        0.0
    } else {
        fraction.clamp(0.0, 1.0)
    }
}

/// A camera that follows a target the way a shipping 2D game wants:
/// a dead zone the target moves inside freely, frame-rate independent
/// smoothing, a look-ahead in the direction of travel, world limits the
/// view never leaves, and a smooth zoom.
///
/// The configuration is plain public data; the follow state (where the
/// dead zone sits, the current look-ahead, the smoothed position) is
/// private. Each frame, [`CameraFollow::update`] writes the camera's
/// `position` (and its `zoom` when [`CameraFollow::target_zoom`] is
/// set); `rotation` and `offset` are left alone. The first update after
/// [`CameraFollow::new`] jumps straight to the target, so a scene starts
/// framed on it; [`CameraFollow::snap_to`] does the same at any time,
/// for a respawn or a cut.
///
/// All distances are world units unless stated; the world is y-down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraFollow {
    /// The dead zone, per side, as fractions of half the view:
    /// `[left, top, right, bottom]`, each in `0..=1`. The target can
    /// move that far from the camera's anchor before the camera moves;
    /// `1.0` lets it reach the view's edge on that side. Measured along
    /// the world axes, whatever the camera's turn. All zero by default:
    /// the camera keeps the target centred.
    pub drag_margins: [f32; 4],
    /// Smoothing half-life per axis, in seconds: the time the camera
    /// takes to cover half the remaining distance to where it wants to
    /// be. `0.0`, the default, follows instantly.
    pub half_life: Vec2,
    /// Look-ahead, in seconds of target travel: the camera leads the
    /// target by its velocity times this. `0.0`, the default, disables
    /// look-ahead.
    pub look_ahead_time: f32,
    /// The longest look-ahead, in world units. Unbounded by default.
    pub look_ahead_max: f32,
    /// Half-life of changes to the look-ahead, in seconds, so a target
    /// that turns round does not swing the camera in one frame.
    /// `0.25` by default.
    pub look_ahead_half_life: f32,
    /// A world rectangle the whole view stays inside, accounting for
    /// zoom, viewport, turn and offset. On an axis where the view is
    /// larger than the limits, the view is centred on them. `None`, the
    /// default, is unlimited.
    pub limits: Option<Rect>,
    /// The zoom (target pixels per world unit) the camera eases toward.
    /// `None`, the default, leaves the camera's zoom alone. A zoom that
    /// is not positive and finite is ignored.
    pub target_zoom: Option<f32>,
    /// Half-life of zoom changes, in seconds. The zoom eases in
    /// logarithmic steps, so zooming in by two and out by two take the
    /// same time. `0.2` by default.
    pub zoom_half_life: f32,
    /// The point the dead zone is centred on: the target, dragged.
    anchor: Vec2,
    /// The current, smoothed look-ahead.
    lead: Vec2,
    /// The smoothed camera position before the hard limit clamp.
    position: Vec2,
    /// Whether an update or a snap has placed the follow yet.
    anchored: bool,
}

impl Default for CameraFollow {
    fn default() -> Self {
        Self::new()
    }
}

impl CameraFollow {
    /// A follow that keeps the target centred, instantly, with no
    /// look-ahead, no limits and no zoom easing.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            drag_margins: [0.0; 4],
            half_life: Vec2::ZERO,
            look_ahead_time: 0.0,
            look_ahead_max: f32::INFINITY,
            look_ahead_half_life: 0.25,
            limits: None,
            target_zoom: None,
            zoom_half_life: 0.2,
            anchor: Vec2::ZERO,
            lead: Vec2::ZERO,
            position: Vec2::ZERO,
            anchored: false,
        }
    }

    /// The same follow with a dead zone of `[left, top, right, bottom]`
    /// fractions of half the view (see [`CameraFollow::drag_margins`]).
    #[must_use]
    pub const fn with_drag_margins(mut self, margins: [f32; 4]) -> Self {
        self.drag_margins = margins;
        self
    }

    /// The same follow smoothed with one half-life, in seconds, on
    /// both axes.
    #[must_use]
    pub const fn with_smoothing(mut self, half_life: f32) -> Self {
        self.half_life = Vec2::new(half_life, half_life);
        self
    }

    /// The same follow smoothed with a half-life per axis, in seconds:
    /// a platformer often wants a slower vertical follow than
    /// horizontal.
    #[must_use]
    pub const fn with_smoothing_axes(mut self, half_life: Vec2) -> Self {
        self.half_life = half_life;
        self
    }

    /// The same follow leading the target by `seconds` of its velocity,
    /// at most `max_distance` world units.
    #[must_use]
    pub const fn with_look_ahead(mut self, seconds: f32, max_distance: f32) -> Self {
        self.look_ahead_time = seconds;
        self.look_ahead_max = max_distance;
        self
    }

    /// The same follow with the look-ahead eased by `half_life`
    /// seconds.
    #[must_use]
    pub const fn with_look_ahead_smoothing(mut self, half_life: f32) -> Self {
        self.look_ahead_half_life = half_life;
        self
    }

    /// The same follow kept inside the world rectangle `limits`.
    #[must_use]
    pub const fn with_limits(mut self, limits: Rect) -> Self {
        self.limits = Some(limits);
        self
    }

    /// The same follow easing the camera toward `zoom` target pixels
    /// per world unit.
    #[must_use]
    pub const fn with_target_zoom(mut self, zoom: f32) -> Self {
        self.target_zoom = Some(zoom);
        self
    }

    /// The same follow with zoom changes eased by `half_life` seconds.
    #[must_use]
    pub const fn with_zoom_smoothing(mut self, half_life: f32) -> Self {
        self.zoom_half_life = half_life;
        self
    }

    /// Move `camera` after `target` (a world point) over `dt` seconds.
    ///
    /// `target_velocity` is the target's velocity in world units per
    /// second, used only for look-ahead (pass zero without it).
    /// `viewport` is the view's size in target pixels. In order: the
    /// zoom eases toward [`CameraFollow::target_zoom`]; the dead zone is
    /// dragged so it contains the target; the look-ahead eases toward
    /// the velocity times [`CameraFollow::look_ahead_time`]; the goal
    /// (dead zone anchor plus look-ahead) is held inside the limits; the
    /// smoothed position eases toward the goal; and the camera takes
    /// that position, clamped once more so a zoom change can never show
    /// past the limits. A non-finite target or velocity is ignored for
    /// that frame. The first update after [`CameraFollow::new`] is a
    /// [`CameraFollow::snap_to`].
    pub fn update(
        &mut self,
        camera: &mut Camera2d,
        target: Vec2,
        target_velocity: Vec2,
        viewport: Vec2,
        dt: f32,
    ) {
        if !self.anchored {
            self.snap_to(camera, target, viewport);
            return;
        }
        if let Some(goal) = self.target_zoom.filter(|zoom| valid_zoom(*zoom)) {
            let k = approach(self.zoom_half_life, dt);
            camera.zoom = if k >= 1.0 || !valid_zoom(camera.zoom) {
                goal
            } else {
                // Equal steps in log space: in by two and out by two
                // take the same time.
                camera.zoom * (goal / camera.zoom).powf(k)
            };
        }
        let half = half_view(camera, viewport);
        if target.is_finite() {
            // The anchor stays where the target sits inside the dead
            // zone; the target at a margin drags it along.
            let [left, top, right, bottom] = self.drag_margins.map(margin);
            self.anchor.x = self
                .anchor
                .x
                .max(target.x - right * half.x)
                .min(target.x + left * half.x);
            self.anchor.y = self
                .anchor
                .y
                .max(target.y - bottom * half.y)
                .min(target.y + top * half.y);
        }
        let wanted = if self.look_ahead_time > 0.0 && target_velocity.is_finite() {
            (target_velocity * self.look_ahead_time).clamp_length_max(self.look_ahead_max)
        } else {
            Vec2::ZERO
        };
        let k = approach(self.look_ahead_half_life, dt);
        self.lead = toward(self.lead, wanted, Vec2::new(k, k));
        let goal = self.limited(self.anchor + self.lead, camera, viewport);
        let k = Vec2::new(
            approach(self.half_life.x, dt),
            approach(self.half_life.y, dt),
        );
        self.position = toward(self.position, goal, k);
        camera.position = self.limited(self.position, camera, viewport);
    }

    /// Jump `camera` to `target` without smoothing: the dead zone is
    /// centred on it, the look-ahead cleared, the zoom set to
    /// [`CameraFollow::target_zoom`] when there is one, and the limits
    /// applied. For a scene start, a respawn or a cut.
    pub fn snap_to(&mut self, camera: &mut Camera2d, target: Vec2, viewport: Vec2) {
        if let Some(zoom) = self.target_zoom.filter(|zoom| valid_zoom(*zoom)) {
            camera.zoom = zoom;
        }
        let target = if target.is_finite() {
            target
        } else {
            camera.position
        };
        self.anchor = target;
        self.lead = Vec2::ZERO;
        self.position = self.limited(target, camera, viewport);
        camera.position = self.position;
        self.anchored = true;
    }

    /// The dead zone as a world rectangle for `camera`'s zoom and a
    /// `viewport` of target pixels: where the target can move without
    /// dragging the camera. For debug drawing and tuning.
    #[must_use]
    pub fn dead_zone(&self, camera: &Camera2d, viewport: Vec2) -> Rect {
        let half = half_view(camera, viewport);
        let [left, top, right, bottom] = self.drag_margins.map(margin);
        Rect::from_min_max(
            self.anchor - Vec2::new(left * half.x, top * half.y),
            self.anchor + Vec2::new(right * half.x, bottom * half.y),
        )
    }

    /// The current look-ahead, in world units: how far the camera's
    /// goal leads the dead zone.
    #[must_use]
    pub const fn look_ahead(&self) -> Vec2 {
        self.lead
    }

    /// `position` for a camera like `camera` moved so its whole view
    /// stays inside [`CameraFollow::limits`]; unchanged without limits.
    fn limited(&self, position: Vec2, camera: &Camera2d, viewport: Vec2) -> Vec2 {
        let Some(limits) = self.limits else {
            return position;
        };
        let half = half_view(camera, viewport);
        let (sin, cos) = camera.rotation.sin_cos();
        let (sin, cos) = (sin.abs(), cos.abs());
        // The world box around the turned view.
        let extent = Vec2::new(cos * half.x + sin * half.y, sin * half.x + cos * half.y);
        // The offset moves the picture, so the world point at the
        // view's centre is the position less the offset in world units.
        let shift = if valid_zoom(camera.zoom) {
            camera.offset.rotate(camera.rotation) / camera.zoom
        } else {
            Vec2::ZERO
        };
        let centre = position - shift;
        let clamped = Vec2::new(
            clamp_axis(centre.x, extent.x, limits.min.x, limits.max.x),
            clamp_axis(centre.y, extent.y, limits.min.y, limits.max.y),
        );
        clamped + shift
    }
}

/// Channels of the shake noise (horizontal, vertical, turn): a salt for
/// each one's lattice, and where in a cell each reads, a third of a cell
/// apart so the three never pass through zero together.
const CHANNELS: [(u32, f32); 3] = [
    (0x5EED_0001, 0.0),
    (0x5EED_0002, 1.0 / 3.0),
    (0x5EED_0003, 2.0 / 3.0),
];

/// Smooth one-dimensional gradient noise in `[-1, 1]` at lattice cell
/// `cell` plus `phase` in `[0, 1)`, seeded by `seed`. Zero at lattice
/// points, C2-continuous between them.
fn gradient_noise(seed: u32, cell: u32, phase: f32) -> f32 {
    let gradient = |cell: u32| hash_to_unit(hash_combine(seed, cell)).mul_add(2.0, -1.0);
    let (g0, g1) = (gradient(cell), gradient(cell.wrapping_add(1)));
    let a = g0 * phase;
    let b = g1 * (phase - 1.0);
    let fade = phase * phase * phase * phase.mul_add(phase.mul_add(6.0, -15.0), 10.0);
    // A 1D gradient lattice peaks at a half; double it to fill [-1, 1].
    ((b - a).mul_add(fade, a) * 2.0).clamp(-1.0, 1.0)
}

/// A trauma-driven camera shake: impacts add trauma, trauma decays
/// linearly, and the shake is `trauma^exponent` scaled into an offset
/// and a turn that wander by smooth, seeded noise.
///
/// Deterministic: the same seed and the same sequence of
/// [`CameraShake::add_trauma`] and [`CameraShake::update`] calls give
/// the same shake on every platform. The noise time is kept as a whole
/// lattice cell plus a fraction, so it never loses precision however
/// long a session runs. [`CameraShake::apply`] adds the shake to a copy
/// of a camera, so the follow and the game never see it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraShake {
    /// Trauma lost per second, linearly. `1.0` by default: a full hit
    /// shakes for a second.
    pub decay: f32,
    /// The shake is `trauma^exponent`; `2.0`, the default, makes small
    /// hits subtle and big ones violent. Negative or NaN acts as zero.
    pub exponent: f32,
    /// The offset at full shake, in target pixels per axis. `(12, 12)`
    /// by default.
    pub max_offset: Vec2,
    /// The turn at full shake, in radians. `0.05` (about three degrees)
    /// by default; `0.0` never turns.
    pub max_rotation: f32,
    /// How fast the shake wanders, in noise lattice cells per second
    /// (roughly direction changes per second). `15.0` by default.
    pub frequency: f32,
    /// The noise seed, already scrambled.
    seed: u32,
    /// Current trauma, `0..=1`.
    trauma: f32,
    /// The noise time: whole lattice cells.
    cell: u32,
    /// The noise time: the fraction of a cell, `0..1`.
    phase: f32,
}

impl CameraShake {
    /// A calm shake whose noise is determined by `seed`, with the
    /// default tuning documented on each field.
    #[must_use]
    pub const fn new(seed: u32) -> Self {
        Self {
            decay: 1.0,
            exponent: 2.0,
            max_offset: Vec2::new(12.0, 12.0),
            max_rotation: 0.05,
            frequency: 15.0,
            seed: hash_u32(seed),
            trauma: 0.0,
            cell: 0,
            phase: 0.0,
        }
    }

    /// The same shake losing `per_second` trauma each second.
    #[must_use]
    pub const fn with_decay(mut self, per_second: f32) -> Self {
        self.decay = per_second;
        self
    }

    /// The same shake with the shake taken as `trauma^exponent`.
    #[must_use]
    pub const fn with_exponent(mut self, exponent: f32) -> Self {
        self.exponent = exponent;
        self
    }

    /// The same shake reaching `pixels` of offset per axis at full
    /// shake, in target pixels.
    #[must_use]
    pub const fn with_max_offset(mut self, pixels: Vec2) -> Self {
        self.max_offset = pixels;
        self
    }

    /// The same shake reaching `radians` of turn at full shake.
    #[must_use]
    pub const fn with_max_rotation(mut self, radians: f32) -> Self {
        self.max_rotation = radians;
        self
    }

    /// The same shake wandering at `hertz` lattice cells per second.
    #[must_use]
    pub const fn with_frequency(mut self, hertz: f32) -> Self {
        self.frequency = hertz;
        self
    }

    /// Add `amount` of trauma (an impact), keeping the total in
    /// `0..=1`. A negative amount calms the shake; NaN is ignored.
    pub fn add_trauma(&mut self, amount: f32) {
        if amount.is_finite() {
            self.trauma = (self.trauma + amount).clamp(0.0, 1.0);
        }
    }

    /// Set the trauma outright, clamped into `0..=1`; NaN is ignored.
    pub fn set_trauma(&mut self, trauma: f32) {
        if !trauma.is_nan() {
            self.trauma = trauma.clamp(0.0, 1.0);
        }
    }

    /// The current trauma, `0..=1`.
    #[must_use]
    pub const fn trauma(&self) -> f32 {
        self.trauma
    }

    /// The current shake strength, `trauma^exponent`, in `0..=1`.
    #[must_use]
    pub fn intensity(&self) -> f32 {
        if self.trauma > 0.0 {
            self.trauma.powf(self.exponent.max(0.0))
        } else {
            0.0
        }
    }

    /// Advance the shake by `dt` seconds: the trauma decays and the
    /// noise moves on. A negative or NaN `dt` does nothing.
    pub fn update(&mut self, dt: f32) {
        if dt.is_nan() || dt <= 0.0 {
            return;
        }
        self.trauma = (self.decay.max(0.0).mul_add(-dt, self.trauma)).max(0.0);
        let cells = dt * self.frequency;
        if cells > 0.0 && cells.is_finite() {
            let total = self.phase + cells;
            let whole = total.floor();
            // Exact for any non-negative float: `phase` stays in [0, 1).
            self.phase = total - whole;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a whole, non-negative cell count reduced below 2^32 first; the noise time wraps"
            )]
            let whole = (whole % 4_294_967_296.0) as u32;
            self.cell = self.cell.wrapping_add(whole);
        }
    }

    /// The current shake as an offset in target pixels and a turn in
    /// radians; both zero when calm.
    #[must_use]
    pub fn sample(&self) -> (Vec2, f32) {
        let strength = self.intensity();
        if strength <= 0.0 {
            return (Vec2::ZERO, 0.0);
        }
        let [x, y, turn] = CHANNELS.map(|(salt, shift)| {
            let phase = self.phase + shift;
            let (cell, phase) = if phase >= 1.0 {
                (self.cell.wrapping_add(1), phase - 1.0)
            } else {
                (self.cell, phase)
            };
            gradient_noise(hash_combine(self.seed, salt), cell, phase)
        });
        let offset = Vec2::new(
            self.max_offset.x * strength * x,
            self.max_offset.y * strength * y,
        );
        (offset, self.max_rotation * strength * turn)
    }

    /// `camera` with the current shake added to its `offset` (target
    /// pixels) and `rotation` (radians). Draw with the result; keep the
    /// original for the follow and for gameplay.
    #[must_use]
    pub fn apply(&self, camera: Camera2d) -> Camera2d {
        let (offset, rotation) = self.sample();
        let mut shaken = camera;
        shaken.offset += offset;
        shaken.rotation += rotation;
        shaken
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: Vec2 = Vec2::new(200.0, 100.0);

    #[test]
    fn instant_follow_centres_and_first_update_snaps() {
        let mut camera = Camera2d::default();
        let mut follow = CameraFollow::new().with_smoothing(0.5);
        follow.update(
            &mut camera,
            Vec2::new(40.0, 30.0),
            Vec2::ZERO,
            VIEW,
            1.0 / 60.0,
        );
        assert_eq!(camera.position, Vec2::new(40.0, 30.0));
    }

    #[test]
    fn smoothing_halves_the_gap_per_half_life_whatever_the_frame_rate() {
        let run = |steps: u32| {
            let mut camera = Camera2d::default();
            let mut follow = CameraFollow::new().with_smoothing(0.25);
            follow.snap_to(&mut camera, Vec2::ZERO, VIEW);
            for _ in 0..steps {
                #[expect(clippy::cast_precision_loss, reason = "small test counts")]
                let dt = 0.25 / steps as f32;
                follow.update(&mut camera, Vec2::new(100.0, 0.0), Vec2::ZERO, VIEW, dt);
            }
            camera.position.x
        };
        assert!((run(1) - 50.0).abs() < 1e-3);
        assert!((run(15) - 50.0).abs() < 1e-3, "{}", run(15));
    }

    #[test]
    fn the_target_moves_inside_the_dead_zone_without_moving_the_camera() {
        let mut camera = Camera2d::default();
        // Half view is 100 x 50 world units; margins of a half allow 50 x 25.
        let mut follow = CameraFollow::new().with_drag_margins([0.5; 4]);
        follow.snap_to(&mut camera, Vec2::ZERO, VIEW);
        follow.update(&mut camera, Vec2::new(45.0, -20.0), Vec2::ZERO, VIEW, 0.1);
        assert_eq!(camera.position, Vec2::ZERO);
        follow.update(&mut camera, Vec2::new(70.0, -40.0), Vec2::ZERO, VIEW, 0.1);
        assert_eq!(camera.position, Vec2::new(20.0, -15.0));
        // Back inside: the camera stays where it was dragged.
        follow.update(&mut camera, Vec2::new(0.0, 0.0), Vec2::ZERO, VIEW, 0.1);
        assert_eq!(camera.position, Vec2::new(20.0, -15.0));
    }

    #[test]
    fn limits_keep_the_whole_view_inside_and_centre_a_small_world() {
        let mut camera = Camera2d::default().with_zoom(2.0);
        let world = Rect::from_xywh(0.0, 0.0, 400.0, 30.0);
        let mut follow = CameraFollow::new().with_limits(world);
        follow.update(&mut camera, Vec2::new(-500.0, 900.0), Vec2::ZERO, VIEW, 0.1);
        // Half view at zoom 2 is 50 x 25 world units; the world is only
        // 30 tall, so the view is centred vertically.
        assert_eq!(camera.position, Vec2::new(50.0, 15.0));
        let seen = camera.visible_rect(VIEW);
        assert!(seen.min.x >= 0.0 && seen.max.x <= 400.0);
    }

    #[test]
    fn look_ahead_leads_the_direction_of_travel_up_to_its_cap() {
        let mut camera = Camera2d::default();
        let mut follow = CameraFollow::new()
            .with_look_ahead(0.5, 30.0)
            .with_look_ahead_smoothing(0.0);
        follow.snap_to(&mut camera, Vec2::ZERO, VIEW);
        follow.update(&mut camera, Vec2::ZERO, Vec2::new(200.0, 0.0), VIEW, 0.1);
        assert!((camera.position - Vec2::new(30.0, 0.0)).length() < 1e-4);
    }

    #[test]
    fn zoom_eases_in_log_space() {
        let mut camera = Camera2d::default();
        let mut follow = CameraFollow::new()
            .with_target_zoom(1.0)
            .with_zoom_smoothing(1.0);
        follow.snap_to(&mut camera, Vec2::ZERO, VIEW);
        follow.target_zoom = Some(4.0);
        follow.update(&mut camera, Vec2::ZERO, Vec2::ZERO, VIEW, 1.0);
        assert!((camera.zoom - 2.0).abs() < 1e-5, "{}", camera.zoom);
    }

    #[test]
    fn shake_is_deterministic_bounded_and_decays_to_nothing() {
        let run = |seed: u32| {
            let mut shake = CameraShake::new(seed);
            shake.add_trauma(1.0);
            let mut samples = [Camera2d::default(); 8];
            for sample in &mut samples {
                shake.update(0.05);
                *sample = shake.apply(Camera2d::default());
            }
            (samples, shake)
        };
        let (a, mut shake) = run(7);
        let (b, _) = run(7);
        let (c, _) = run(8);
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(a.iter().any(|camera| camera.offset.length() > 1.0));
        assert!(
            a.iter()
                .all(|camera| camera.offset.x.abs() <= 12.0 && camera.rotation.abs() <= 0.05)
        );
        shake.update(1.0);
        assert_eq!(shake.trauma(), 0.0);
        assert_eq!(shake.apply(Camera2d::default()), Camera2d::default());
    }
}
