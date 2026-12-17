//! Combining poses: weighted blends, masks, additive layers, blend spaces,
//! cross-fades and inertialisation.

use renew_fixed::{Angle, Fine, Fixed, Quat, Vec2, Vec3};

use crate::error::AnimError;
use crate::math::{self, Fnv, Trs};
use crate::skeleton::{JointMask, Pose};

#[inline]
fn mix(a: &Trs, b: &Trs, w: Fixed) -> Trs {
    Trs {
        translation: if a.translation == b.translation {
            a.translation
        } else {
            math::lerp3(a.translation, b.translation, w)
        },
        rotation: if a.rotation == b.rotation {
            a.rotation
        } else {
            math::nlerp(a.rotation, b.rotation, w)
        },
        scale: if a.scale == b.scale {
            a.scale
        } else {
            math::lerp3(a.scale, b.scale, w)
        },
    }
}

/// `out = a` blended towards `b` by `weight` (0 gives `a`, 1 gives `b`).
/// Rotations take the shorter arc. Writes as many joints as all three
/// poses share. `weight` is held to `0..=1`.
pub fn blend(out: &mut Pose, a: &Pose, b: &Pose, weight: Fixed) {
    let w = weight.clamp(Fixed::ZERO, Fixed::ONE);
    let joints = out
        .joints_mut()
        .iter_mut()
        .zip(a.joints().iter().zip(b.joints()));
    if w == Fixed::ZERO {
        for (o, (a, _)) in joints {
            *o = *a;
        }
    } else if w == Fixed::ONE {
        for (o, (_, b)) in joints {
            *o = *b;
        }
    } else {
        for (o, (a, b)) in joints {
            *o = mix(a, b, w);
        }
    }
}

/// Blends `b` into `acc` in place: each joint moves towards `b` by
/// `weight` times its mask weight (or just `weight` without a mask), held
/// to `0..=1`.
pub fn blend_in_place(acc: &mut Pose, b: &Pose, weight: Fixed, mask: Option<&JointMask>) {
    let weight = weight.clamp(Fixed::ZERO, Fixed::ONE);
    if weight == Fixed::ZERO {
        return;
    }
    for (joint, (a, b)) in acc.joints_mut().iter_mut().zip(b.joints()).enumerate() {
        let w = match mask {
            Some(m) => weight * m.weight(joint),
            None => weight,
        };
        if w >= Fixed::ONE {
            *a = *b;
        } else if w > Fixed::ZERO {
            *a = mix(a, b, w);
        }
    }
}

/// Weighted blend of any number of poses. Weights need not sum to one;
/// non-positive weights are skipped. With no positive weight `out` is left
/// as it was.
///
/// Translations and scales come out as the exact weighted mean; rotations
/// are folded in one at a time along shorter arcs, which matches the mean
/// closely for the nearby poses a blend space mixes.
pub fn blend_weighted(out: &mut Pose, inputs: &[(&Pose, Fixed)]) {
    let mut total = Fixed::ZERO;
    for (pose, weight) in inputs {
        if *weight <= Fixed::ZERO {
            continue;
        }
        if total == Fixed::ZERO {
            for (o, p) in out.joints_mut().iter_mut().zip(pose.joints()) {
                *o = *p;
            }
            total = *weight;
        } else {
            total += *weight;
            blend_in_place(out, pose, *weight / total, None);
        }
    }
}

/// Applies an additive pose on top of `base`: translation is added,
/// rotation is post-multiplied in the joint's own space, scale is
/// multiplied — each scaled by `weight` times the joint's mask weight.
///
/// Any weight is meaningful. Between zero and one the additive is applied
/// in part; a negative weight takes it away again (weight −1 undoes weight
/// +1), and a weight above one exaggerates it, with the rotation's angle
/// scaled rather than extrapolated along a chord.
pub fn add(base: &mut Pose, additive: &Pose, weight: Fixed, mask: Option<&JointMask>) {
    if weight == Fixed::ZERO {
        return;
    }
    for (joint, (b, a)) in base
        .joints_mut()
        .iter_mut()
        .zip(additive.joints())
        .enumerate()
    {
        let w = match mask {
            Some(m) => weight * m.weight(joint),
            None => weight,
        };
        if w == Fixed::ZERO {
            continue;
        }
        if a.translation != Vec3::ZERO {
            b.translation += a.translation * w;
        }
        if a.rotation != Quat::IDENTITY {
            let delta = if w == Fixed::ONE {
                a.rotation
            } else if w > Fixed::ZERO && w < Fixed::ONE {
                math::nlerp_or_slerp(Quat::IDENTITY, a.rotation, w, crate::clip::NLERP_MIN_DOT)
            } else {
                // Beyond the ends the angle itself is scaled: a negative
                // weight undoes the rotation, a weight of two doubles it.
                Quat::from_scaled_axis(a.rotation.canonical().to_scaled_axis() * w)
            };
            b.rotation = math::quat_mul(b.rotation, delta);
        }
        if a.scale != Vec3::ONE {
            b.scale = b.scale.component_mul(math::lerp3(Vec3::ONE, a.scale, w));
        }
    }
}

/// `out = pose` relative to `reference`: the additive pose that [`add`]
/// would apply to `reference` to get `pose` back.
pub fn difference(out: &mut Pose, pose: &Pose, reference: &Pose) {
    for (o, (p, r)) in out
        .joints_mut()
        .iter_mut()
        .zip(pose.joints().iter().zip(reference.joints()))
    {
        let div = |a: Fixed, b: Fixed| if b == Fixed::ZERO { a } else { a / b };
        *o = Trs {
            translation: p.translation - r.translation,
            rotation: math::quat_mul(math::quat_conj(r.rotation), p.rotation),
            scale: Vec3::new(
                div(p.scale.x, r.scale.x),
                div(p.scale.y, r.scale.y),
                div(p.scale.z, r.scale.z),
            ),
        };
    }
}

/// The shape of a cross-fade's weight over its duration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum FadeCurve {
    /// Constant rate.
    Linear,
    /// Eases in and out (smoothstep).
    #[default]
    Smooth,
    /// Starts slowly.
    EaseIn,
    /// Ends slowly.
    EaseOut,
}

impl FadeCurve {
    /// Maps linear progress `0..=1` to a blend weight `0..=1`.
    #[must_use]
    pub fn apply(self, progress: Fixed) -> Fixed {
        let t = progress.clamp(Fixed::ZERO, Fixed::ONE);
        match self {
            Self::Linear => t,
            Self::Smooth => t * t * (Fixed::from_int(3) - t - t),
            Self::EaseIn => t * t,
            Self::EaseOut => {
                let r = Fixed::ONE - t;
                Fixed::ONE - r * r
            }
        }
    }
}

/// A timed blend from one pose source to another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CrossFade {
    duration: Fixed,
    elapsed: Fixed,
    curve: FadeCurve,
}

impl CrossFade {
    /// A fade lasting `duration` seconds; zero or less finishes at once.
    #[must_use]
    pub fn new(duration: Fixed, curve: FadeCurve) -> Self {
        Self {
            duration: duration.max(Fixed::ZERO),
            elapsed: Fixed::ZERO,
            curve,
        }
    }

    /// Advances the fade by `dt` seconds, stopping at its end. A fade only
    /// runs forwards: a negative `dt` is treated as zero, as everywhere in
    /// this crate.
    pub fn advance(&mut self, dt: Fixed) {
        self.elapsed = (self.elapsed + dt.max(Fixed::ZERO)).min(self.duration);
    }

    /// The weight of the incoming source, `0..=1`.
    #[must_use]
    pub fn weight(&self) -> Fixed {
        if self.finished() {
            Fixed::ONE
        } else {
            self.curve.apply(self.elapsed / self.duration)
        }
    }

    /// Whether the incoming source has fully taken over.
    #[must_use]
    pub fn finished(&self) -> bool {
        self.elapsed >= self.duration
    }
}

/// Samples placed along one parameter (speed, say); the two nearest the
/// parameter's value are blended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlendSpace1D {
    points: Vec<Fixed>,
}

impl BlendSpace1D {
    /// Builds a space from sample positions, strictly increasing.
    ///
    /// # Errors
    ///
    /// If there are no positions or they are not strictly increasing.
    pub fn new(points: &[Fixed]) -> Result<Self, AnimError> {
        if points.is_empty() {
            return Err(AnimError::Empty);
        }
        if points.windows(2).any(|w| w[1] <= w[0]) {
            return Err(AnimError::InvalidParameter(
                "blend space positions must increase strictly",
            ));
        }
        Ok(Self {
            points: points.to_vec(),
        })
    }

    /// Number of samples.
    #[must_use]
    pub fn len(&self) -> usize {
        self.points.len()
    }

    /// Always false: a space has at least one sample.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// The two samples bracketing `x` and how far `x` is from the first
    /// towards the second (`0..=1`). Outside the range both are the nearest
    /// end sample.
    #[must_use]
    pub fn bracket(&self, x: Fixed) -> (usize, usize, Fixed) {
        let last = self.points.len() - 1;
        let after = self.points.partition_point(|p| *p <= x);
        if after == 0 {
            (0, 0, Fixed::ZERO)
        } else if after > last {
            (last, last, Fixed::ZERO)
        } else {
            let (a, b) = (self.points[after - 1], self.points[after]);
            (after - 1, after, (x - a) / (b - a))
        }
    }

    /// Writes each sample's weight for parameter `x`; they sum to one.
    pub fn weights(&self, x: Fixed, out: &mut [Fixed]) {
        out.fill(Fixed::ZERO);
        let (a, b, t) = self.bracket(x);
        if let Some(w) = out.get_mut(a) {
            *w = Fixed::ONE - t;
        }
        if a != b
            && let Some(w) = out.get_mut(b)
        {
            *w = t;
        }
    }
}

/// How a two-parameter blend space measures closeness between samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlendSpace2DMode {
    /// The parameters are independent axes (lean × pitch, say).
    Cartesian,
    /// The parameters are a velocity: samples are compared by speed and by
    /// direction separately, so a slow forward walk and a fast forward run
    /// blend without pulling in the strafes. A sample at the origin is the
    /// idle.
    Directional,
}

/// Samples placed freely on a plane and blended by gradient bands: each
/// sample's influence falls off linearly towards every other sample, which
/// needs no triangulation and gives every sample full weight at its own
/// position.
///
/// Everything that depends only on the samples is worked out once, at
/// construction: positions are rescaled so that the set spans a fixed
/// range whatever units it was authored in (samples a hundredth apart
/// blend as precisely as samples a hundred apart), and each pair's
/// direction and reciprocal length are stored. A query then costs one
/// length and one arctangent, plus a few multiplies per pair of samples.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlendSpace2D {
    points: Vec<Vec2>,
    mode: BlendSpace2DMode,
    /// What is subtracted from a parameter, and the size it is divided by,
    /// to bring it into the rescaled space.
    origin: Vec2,
    extent: Fixed,
    /// Each sample: rescaled position, distance from the origin, bearing.
    samples: Vec<Sample>,
    /// Each ordered pair `(i, j)`, row by row.
    pairs: Vec<Pair>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sample {
    position: Vec2,
    magnitude: Fixed,
    bearing: Angle,
}

/// What sample `i` needs to know about sample `j`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pair {
    /// From `i` towards `j`, in the space the mode compares in.
    toward: Vec2,
    /// One over the squared length of `toward`; zero when the two cannot
    /// be told apart, which leaves the pair without influence.
    inverse_length: Fine,
    /// Directional mode: one over the mean of the two samples' speeds.
    inverse_mean: Fine,
}

/// How much one radian of direction difference counts against one unit of
/// relative speed difference.
const DIRECTION_SCALE: Fixed = Fixed::from_int(2);

/// The range a sample set is rescaled to span.
const SPAN: i128 = 64;

impl BlendSpace2D {
    /// Builds a space from sample positions.
    ///
    /// # Errors
    ///
    /// If there are no positions or two coincide.
    pub fn new(points: &[Vec2], mode: BlendSpace2DMode) -> Result<Self, AnimError> {
        let Some(first) = points.first() else {
            return Err(AnimError::Empty);
        };
        for (i, p) in points.iter().enumerate() {
            if points[..i].contains(p) {
                return Err(AnimError::InvalidParameter(
                    "blend space positions must be distinct",
                ));
            }
        }
        // Cartesian positions are measured from the corner of their bounding
        // box; directional ones from the true origin, which is the idle.
        let (low, high) = points.iter().fold((*first, *first), |(low, high), p| {
            (low.component_min(*p), high.component_max(*p))
        });
        let (origin, extent) = match mode {
            BlendSpace2DMode::Cartesian => (low, (high.x - low.x).max(high.y - low.y)),
            BlendSpace2DMode::Directional => (
                Vec2::ZERO,
                points
                    .iter()
                    .fold(Fixed::ZERO, |m, p| m.max(p.x.abs()).max(p.y.abs())),
            ),
        };
        let mut space = Self {
            points: points.to_vec(),
            mode,
            origin,
            extent: if extent > Fixed::ZERO {
                extent
            } else {
                Fixed::ONE
            },
            samples: Vec::with_capacity(points.len()),
            pairs: Vec::with_capacity(points.len() * points.len()),
        };
        for p in points {
            let position = space.rescale(*p);
            space.samples.push(Sample {
                position,
                magnitude: position.length(),
                bearing: Angle::atan2(position.y, position.x),
            });
        }
        for i in 0..points.len() {
            for j in 0..points.len() {
                let pair = space.pair(i, j);
                space.pairs.push(pair);
            }
        }
        Ok(space)
    }

    /// A parameter in the rescaled space the samples were stored in.
    fn rescale(&self, p: Vec2) -> Vec2 {
        let extent = i128::from(self.extent.to_bits());
        let scale = |v: Fixed, origin: Fixed| {
            let offset = i128::from(v.to_bits()) - i128::from(origin.to_bits());
            let scaled = offset.saturating_mul(SPAN << 16) / extent;
            Fixed::from_bits(i64::try_from(scaled).unwrap_or(if scaled < 0 {
                i64::MIN
            } else {
                i64::MAX
            }))
        };
        Vec2::new(scale(p.x, self.origin.x), scale(p.y, self.origin.y))
    }

    fn pair(&self, i: usize, j: usize) -> Pair {
        let (a, b) = (self.samples[i], self.samples[j]);
        let nothing = Pair {
            toward: Vec2::ZERO,
            inverse_length: Fine::ZERO,
            inverse_mean: Fine::ZERO,
        };
        if i == j {
            return nothing;
        }
        let mean = (a.magnitude + b.magnitude) * Fixed::HALF;
        let (toward, inverse_mean) = match self.mode {
            BlendSpace2DMode::Directional if mean > Fixed::ZERO => {
                let inverse_mean = Fine::recip_of(mean);
                // A sample at the origin has no direction to differ in.
                let turn = if a.magnitude == Fixed::ZERO || b.magnitude == Fixed::ZERO {
                    Fixed::ZERO
                } else {
                    (b.bearing - a.bearing).to_radians()
                };
                (
                    Vec2::new(
                        inverse_mean.mul_fixed(b.magnitude - a.magnitude),
                        turn * DIRECTION_SCALE,
                    ),
                    inverse_mean,
                )
            }
            _ => (b.position - a.position, Fine::ZERO),
        };
        let length = toward.dot(toward);
        if length <= Fixed::ZERO {
            return nothing;
        }
        Pair {
            toward,
            inverse_length: Fine::recip_of(length),
            inverse_mean,
        }
    }

    /// Number of samples.
    #[must_use]
    pub fn len(&self) -> usize {
        self.points.len()
    }

    /// Always false: a space has at least one sample.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// Writes each sample's weight for parameter `p`; they sum to one.
    /// Any parameter is accepted: one far outside the samples gives the
    /// nearest sample (or samples) its weight.
    pub fn weights(&self, p: Vec2, out: &mut [Fixed]) {
        out.fill(Fixed::ZERO);
        let count = self.samples.len();
        let n = count.min(out.len());
        let q = self.rescale(p);
        let directional = self.mode == BlendSpace2DMode::Directional;
        let magnitude = if directional { q.length() } else { Fixed::ZERO };
        let bearing = Angle::atan2(q.y, q.x);
        let mut total = Fixed::ZERO;
        for (i, slot) in out.iter_mut().enumerate().take(n) {
            let sample = self.samples[i];
            let turn = if directional && sample.magnitude > Fixed::ZERO && magnitude > Fixed::ZERO {
                (bearing - sample.bearing).to_radians() * DIRECTION_SCALE
            } else {
                Fixed::ZERO
            };
            let mut w = Fixed::ONE;
            for pair in &self.pairs[i * count..(i + 1) * count] {
                if pair.inverse_length == Fine::ZERO {
                    continue;
                }
                let offset = if directional && pair.inverse_mean != Fine::ZERO {
                    Vec2::new(
                        pair.inverse_mean.mul_fixed(magnitude - sample.magnitude),
                        turn,
                    )
                } else {
                    q - sample.position
                };
                let along = pair.inverse_length.mul_fixed(offset.dot(pair.toward));
                w = w.min((Fixed::ONE - along).max(Fixed::ZERO));
                if w == Fixed::ZERO {
                    break;
                }
            }
            *slot = w;
            total += w;
        }
        if total == Fixed::ZERO {
            // Outside every band: fall back to the nearest sample.
            let nearest = (0..n).min_by_key(|i| (self.samples[*i].position - q).length_squared());
            if let Some(i) = nearest {
                out[i] = Fixed::ONE;
            }
            return;
        }
        for w in &mut out[..n] {
            *w = w.div_or(total, Fixed::ZERO);
        }
    }
}

/// A fifth-order decay of an offset to zero that starts with the offset's
/// current value and velocity and lands with zero velocity and
/// acceleration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Quintic {
    x0: Fixed,
    v: Fixed,
    half_a: Fixed,
    c: Fixed,
    b: Fixed,
    a: Fixed,
    duration: Fixed,
}

impl Quintic {
    fn new(x0: Fixed, v0: Fixed, duration: Fixed) -> Self {
        if x0 <= Fixed::ZERO || duration <= Fixed::ZERO {
            return Self::default();
        }
        // Moving away from the target would overshoot; start from rest instead.
        let v0 = v0.min(Fixed::ZERO);
        let mut t1 = duration;
        if v0 < Fixed::ZERO {
            // Never take longer than the current velocity would need.
            t1 = t1.min(Fixed::from_int(-5) * x0 / v0);
        }
        if t1 <= Fixed::ZERO {
            return Self::default();
        }
        // In normalised time u = t / t1 the coefficients stay near x0 in size.
        let v = v0 * t1;
        let acc = (Fixed::from_int(-8) * v - Fixed::from_int(20) * x0).max(Fixed::ZERO);
        let half = Fixed::HALF;
        Self {
            x0,
            v,
            half_a: acc * half,
            c: -(Fixed::from_int(3) * acc + Fixed::from_int(12) * v + Fixed::from_int(20) * x0)
                * half,
            b: (Fixed::from_int(3) * acc + Fixed::from_int(16) * v + Fixed::from_int(30) * x0)
                * half,
            a: -(acc + Fixed::from_int(6) * v + Fixed::from_int(12) * x0) * half,
            duration: t1,
        }
    }

    fn eval(&self, t: Fixed) -> Fixed {
        if self.duration <= Fixed::ZERO || t >= self.duration {
            return Fixed::ZERO;
        }
        let u = t / self.duration;
        let x =
            self.x0 + u * (self.v + u * (self.half_a + u * (self.c + u * (self.b + u * self.a))));
        x.max(Fixed::ZERO)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct JointOffset {
    direction: Vec3,
    translation: Quintic,
    axis: Vec3,
    rotation: Quintic,
    scale: Vec3,
}

/// Pop-free transitions without cross-fading.
///
/// At a switch, the difference between the pose that was showing and the
/// pose the new source produces is captured per joint, together with how
/// fast it was changing; from then on only the new source is evaluated and
/// the captured offset is added back, decaying smoothly to zero. One source
/// is evaluated instead of two, and momentum carries through the switch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inertializer {
    joints: Vec<JointOffset>,
    fade: Quintic,
    elapsed: Fixed,
    duration: Fixed,
    active: bool,
}

impl Inertializer {
    /// An idle inertialiser for `joint_count` joints.
    #[must_use]
    pub fn new(joint_count: usize) -> Self {
        Self {
            joints: vec![JointOffset::default(); joint_count],
            fade: Quintic::default(),
            elapsed: Fixed::ZERO,
            duration: Fixed::ZERO,
            active: false,
        }
    }

    /// Captures the offsets for a switch.
    ///
    /// `from` is the pose shown last tick (after any earlier
    /// inertialisation), `from_previous` the one shown the tick before
    /// that, `dt` the time between them, and `to` what the new source
    /// produces now. The offsets decay over `duration` seconds. Without a
    /// positive `dt` the offsets start at rest; without a positive
    /// `duration` nothing is started.
    pub fn start(
        &mut self,
        from: &Pose,
        from_previous: &Pose,
        dt: Fixed,
        to: &Pose,
        duration: Fixed,
    ) {
        self.elapsed = Fixed::ZERO;
        self.duration = duration.max(Fixed::ZERO);
        self.active = self.duration > Fixed::ZERO;
        self.fade = Quintic::new(Fixed::ONE, Fixed::ZERO, self.duration);
        self.joints.resize(to.len(), JointOffset::default());
        let rate = |now: Fixed, before: Fixed| {
            if dt > Fixed::ZERO {
                (now - before) / dt
            } else {
                Fixed::ZERO
            }
        };
        for (joint, slot) in self.joints.iter_mut().enumerate() {
            let target = to.joints()[joint];
            let now = from.joints().get(joint).copied().unwrap_or(target);
            let before = from_previous.joints().get(joint).copied().unwrap_or(now);
            *slot = JointOffset::default();

            let offset = now.translation - target.translation;
            if let Some((direction, x0)) = offset.normalize_and_length() {
                let x_before = (before.translation - target.translation).dot(direction);
                slot.direction = direction;
                slot.translation = Quintic::new(x0, rate(x0, x_before), self.duration);
            }

            let inverse = math::quat_conj(target.rotation);
            let mut q = math::quat_mul(now.rotation, inverse);
            if q.w < Fixed::ZERO {
                q = -q;
            }
            let (axis, angle) = q.to_axis_angle();
            let x0 = angle.to_radians().abs();
            if x0 > Fixed::ZERO {
                let qb = math::quat_mul(before.rotation, inverse);
                let along = Vec3::new(qb.x, qb.y, qb.z).dot(axis);
                let x_before = Angle::atan2(along, qb.w).to_radians() * Fixed::TWO;
                // The same rotation has two angles a full turn apart; take
                // the one nearer the current offset.
                let x_before = if x_before - x0 > Fixed::PI {
                    x_before - Fixed::TAU
                } else if x0 - x_before > Fixed::PI {
                    x_before + Fixed::TAU
                } else {
                    x_before
                };
                slot.axis = axis;
                slot.rotation = Quintic::new(x0, rate(x0, x_before), self.duration);
            }
            slot.scale = now.scale - target.scale;
        }
    }

    /// Advances by `dt` and adds the decayed offsets onto `pose`, which
    /// holds the new source's output for this tick.
    /// A negative `dt` is treated as zero.
    pub fn apply(&mut self, pose: &mut Pose, dt: Fixed) {
        if !self.active {
            return;
        }
        self.elapsed += dt.max(Fixed::ZERO);
        if self.elapsed >= self.duration {
            self.active = false;
            return;
        }
        let fade = self.fade.eval(self.elapsed);
        for (slot, joint) in self.joints.iter().zip(pose.joints_mut()) {
            let x = slot.translation.eval(self.elapsed);
            if x > Fixed::ZERO {
                joint.translation += slot.direction * x;
            }
            let angle = slot.rotation.eval(self.elapsed);
            if angle > Fixed::ZERO {
                let delta = Quat::from_axis_angle(slot.axis, Angle::from_radians(angle));
                joint.rotation = math::quat_mul(delta, joint.rotation);
            }
            if slot.scale != Vec3::ZERO {
                joint.scale += slot.scale * fade;
            }
        }
    }

    /// Whether offsets are still being applied.
    #[must_use]
    pub fn active(&self) -> bool {
        self.active
    }

    /// Drops any offsets in progress.
    pub fn cancel(&mut self) {
        self.active = false;
    }

    /// FNV-1a over the captured offsets and the clock.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut h = Fnv::new();
        h.u32(u32::from(self.active));
        h.fixed(self.elapsed);
        h.fixed(self.duration);
        if self.active {
            for j in &self.joints {
                h.vec3(j.direction);
                h.vec3(j.axis);
                h.vec3(j.scale);
                for q in [&j.translation, &j.rotation] {
                    for v in [q.x0, q.v, q.half_a, q.c, q.b, q.a, q.duration] {
                        h.fixed(v);
                    }
                }
            }
        }
        h.finish()
    }
}

/// An [`Inertializer`] that keeps the pose history itself.
///
/// Run every tick's final pose through [`Self::filter`]; pass a duration
/// on the tick the source of the pose switches (for an [`crate::Animator`]
/// with zero-length transitions, when `transition_started` is true). The
/// switch is smoothed using the two poses that were output before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InertialFilter {
    inertializer: Inertializer,
    last: Pose,
    before: Pose,
    last_dt: Fixed,
    recorded: u32,
}

impl InertialFilter {
    /// A filter for `joint_count` joints with no history yet.
    #[must_use]
    pub fn new(joint_count: usize) -> Self {
        Self {
            inertializer: Inertializer::new(joint_count),
            last: Pose::new(joint_count),
            before: Pose::new(joint_count),
            last_dt: Fixed::ZERO,
            recorded: 0,
        }
    }

    /// Smooths `pose` in place and records it. `switch` is `Some(seconds)`
    /// on a tick whose pose comes from a new source; the discontinuity is
    /// then spread over that many seconds. `dt` is the tick length.
    pub fn filter(&mut self, pose: &mut Pose, switch: Option<Fixed>, dt: Fixed) {
        if let Some(duration) = switch {
            if self.recorded >= 2 {
                self.inertializer
                    .start(&self.last, &self.before, self.last_dt, pose, duration);
            } else if self.recorded == 1 {
                self.inertializer
                    .start(&self.last, &self.last, Fixed::ZERO, pose, duration);
            }
        }
        self.inertializer.apply(pose, dt);
        core::mem::swap(&mut self.last, &mut self.before);
        self.last.copy_from(pose);
        self.last_dt = dt;
        self.recorded = (self.recorded + 1).min(2);
    }

    /// Whether a switch is still being smoothed.
    #[must_use]
    pub fn active(&self) -> bool {
        self.inertializer.active()
    }

    /// Forgets the history and any switch in progress. Call after
    /// teleporting or re-posing a character outright.
    pub fn reset(&mut self) {
        self.inertializer.cancel();
        self.recorded = 0;
    }

    /// FNV-1a over the offsets in flight and the recorded history.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut h = Fnv::new();
        h.u64(self.inertializer.digest());
        h.u32(self.recorded);
        h.fixed(self.last_dt);
        h.u64(self.last.digest());
        h.u64(self.before.digest());
        h.finish()
    }
}
