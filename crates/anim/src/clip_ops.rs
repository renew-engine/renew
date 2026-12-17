//! Operations that turn one clip into another or read motion out of it:
//! root motion, additive conversion, key reduction, quantisation, time
//! warping, and the sync tracks that keep two gaits in step.

use renew_fixed::{Fixed, Quat, Transform3, Vec3};

use crate::clip::{
    Clip, ClipEvent, Interpolation, LoopMode, RawChannel, Target, rem, validate_keys,
};
use crate::error::AnimError;
use crate::math::{self, Trs};
use crate::skeleton::{Pose, Skeleton};

/// Which parts of a root joint's animation count as movement of the whole
/// character rather than as pose.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one independent switch per extracted component"
)]
pub struct RootMotion {
    /// The joint that carries the character's travel.
    pub joint: usize,
    /// Extract sideways travel.
    pub translation_x: bool,
    /// Extract vertical travel.
    pub translation_y: bool,
    /// Extract forward travel.
    pub translation_z: bool,
    /// Extract turning about the up axis.
    pub yaw: bool,
    /// The root joint's rest transform: what an evaluated pose holds for
    /// the components a clip does not animate, and so what root motion is
    /// measured against for them. Leave it at the identity only if the
    /// joint rests there.
    pub rest: Trs,
}

impl RootMotion {
    /// The usual locomotion setup: travel on the ground plane and turning
    /// are extracted; height stays in the pose.
    #[must_use]
    pub const fn planar(joint: usize) -> Self {
        Self {
            joint,
            translation_x: true,
            translation_y: false,
            translation_z: true,
            yaw: true,
            rest: Trs::IDENTITY,
        }
    }

    /// [`Self::planar`] with the joint's rest transform taken from its
    /// skeleton.
    #[must_use]
    pub fn for_skeleton(skeleton: &Skeleton, joint: usize) -> Self {
        Self::planar(joint).with_rest(*skeleton.rest(joint))
    }

    /// The same settings with the root joint's rest transform set.
    #[must_use]
    pub const fn with_rest(mut self, rest: Trs) -> Self {
        self.rest = rest;
        self
    }

    /// The extracted part of a root transform.
    #[must_use]
    pub fn motion_of(&self, root: &Trs) -> Transform3 {
        let t = root.translation;
        let pick = |on: bool, v: Fixed| if on { v } else { Fixed::ZERO };
        let rotation = if self.yaw {
            let q = root.rotation;
            math::normalize_raw([0, q.y.to_bits(), 0, q.w.to_bits()])
        } else {
            Quat::IDENTITY
        };
        Transform3::new(
            Vec3::new(
                pick(self.translation_x, t.x),
                pick(self.translation_y, t.y),
                pick(self.translation_z, t.z),
            ),
            rotation,
        )
    }

    /// Removes the extracted motion from a pose's root joint, leaving the
    /// character animating in place.
    pub fn strip(&self, pose: &mut Pose) {
        let Some(root) = pose.joints_mut().get_mut(self.joint) else {
            return;
        };
        let motion = self.motion_of(root);
        let inverse = math::quat_conj(motion.rotation);
        root.translation = math::rotate(inverse, root.translation - motion.translation);
        root.rotation = math::quat_mul(inverse, root.rotation);
    }
}

/// How far a reduced key may stray from the original, per channel kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tolerance {
    /// Largest translation error per component, in metres.
    pub translation: Fixed,
    /// Largest rotation error per quaternion component.
    pub rotation: Fixed,
    /// Largest scale error per component.
    pub scale: Fixed,
}

impl Default for Tolerance {
    /// A tenth of a millimetre, about a hundredth of a degree, and a
    /// ten-thousandth of scale.
    fn default() -> Self {
        Self {
            translation: Fixed::from_ratio(1, 10_000),
            rotation: Fixed::from_ratio(1, 10_000),
            scale: Fixed::from_ratio(1, 10_000),
        }
    }
}

/// A monotone remapping of normalised time: playback phase in, clip phase
/// out. Piecewise linear through its points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimeWarp {
    points: Vec<(Fixed, Fixed)>,
}

impl TimeWarp {
    /// Builds a warp through `points`, which must run from `(0, 0)` to
    /// `(1, 1)` and increase strictly in both coordinates.
    ///
    /// # Errors
    ///
    /// If the points do not satisfy that.
    pub fn new(points: &[(Fixed, Fixed)]) -> Result<Self, AnimError> {
        let (Some(first), Some(last)) = (points.first(), points.last()) else {
            return Err(AnimError::Empty);
        };
        if *first != (Fixed::ZERO, Fixed::ZERO) || *last != (Fixed::ONE, Fixed::ONE) {
            return Err(AnimError::InvalidParameter(
                "a time warp runs from (0, 0) to (1, 1)",
            ));
        }
        if points
            .windows(2)
            .any(|w| w[1].0 <= w[0].0 || w[1].1 <= w[0].1)
        {
            return Err(AnimError::InvalidParameter(
                "time warp points must increase strictly",
            ));
        }
        Ok(Self {
            points: points.to_vec(),
        })
    }

    /// Clip phase for a playback phase; the input is clamped to `0..=1`.
    #[must_use]
    pub fn apply(&self, phase: Fixed) -> Fixed {
        let x = phase.clamp(Fixed::ZERO, Fixed::ONE);
        let i = self
            .points
            .partition_point(|p| p.0 <= x)
            .clamp(1, self.points.len() - 1);
        let (a, b) = (self.points[i - 1], self.points[i]);
        math::lerp(a.1, b.1, (x - a.0) / (b.0 - a.0))
    }

    /// Playback phase for a clip phase: the inverse of [`Self::apply`].
    #[must_use]
    pub fn inverse(&self, phase: Fixed) -> Fixed {
        let y = phase.clamp(Fixed::ZERO, Fixed::ONE);
        let i = self
            .points
            .partition_point(|p| p.1 <= y)
            .clamp(1, self.points.len() - 1);
        let (a, b) = (self.points[i - 1], self.points[i]);
        math::lerp(a.0, b.0, (y - a.1) / (b.1 - a.1))
    }
}

/// Marker positions within one cycle of a clip, used to keep clips of
/// different lengths in step: marker `k` of one clip lines up with marker
/// `k` of another (left foot down with left foot down).
///
/// Sync phase runs `0..1` over the cycle, with marker `k` of `n` at `k / n`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncTrack {
    marks: Vec<Fixed>,
}

impl SyncTrack {
    /// Builds a track from normalised marker times in `0..1`, strictly
    /// increasing.
    ///
    /// # Errors
    ///
    /// If there are no markers or they are out of range or order.
    pub fn new(marks: &[Fixed]) -> Result<Self, AnimError> {
        if marks.is_empty() {
            return Err(AnimError::Empty);
        }
        if marks.iter().any(|m| *m < Fixed::ZERO || *m >= Fixed::ONE)
            || marks.windows(2).any(|w| w[1] <= w[0])
        {
            return Err(AnimError::InvalidParameter(
                "sync markers must lie in 0..1 and increase strictly",
            ));
        }
        Ok(Self {
            marks: marks.to_vec(),
        })
    }

    /// Builds a track from a clip's events whose names are in `names`.
    ///
    /// # Errors
    ///
    /// If the clip has no duration or no such events, or two fall at the
    /// same normalised time.
    pub fn from_events(clip: &Clip, names: &[&str]) -> Result<Self, AnimError> {
        if clip.duration() <= Fixed::ZERO {
            return Err(AnimError::InvalidParameter("clip has no duration"));
        }
        let marks: Vec<Fixed> = clip
            .events()
            .iter()
            .filter(|e| names.contains(&e.name.as_str()) && e.time < clip.duration())
            .map(|e| e.time / clip.duration())
            .collect();
        Self::new(&marks)
    }

    /// Number of markers per cycle.
    #[must_use]
    pub fn len(&self) -> usize {
        self.marks.len()
    }

    /// Always false: a track has at least one marker.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.marks.is_empty()
    }

    fn count(&self) -> Fixed {
        Fixed::from_int(i32::try_from(self.marks.len()).unwrap_or(i32::MAX))
    }

    /// Length of the segment that starts at marker `k`, as a fraction of
    /// the cycle.
    #[must_use]
    pub fn segment_length(&self, k: usize) -> Fixed {
        let n = self.marks.len();
        let k = k.min(n - 1);
        if k + 1 == n {
            self.marks[0] + Fixed::ONE - self.marks[k]
        } else {
            self.marks[k + 1] - self.marks[k]
        }
    }

    /// The segment a sync phase falls in.
    #[must_use]
    pub fn segment_at(&self, sync: Fixed) -> usize {
        let x = rem(sync, Fixed::ONE) * self.count();
        usize::try_from(x.floor_int())
            .unwrap_or(0)
            .min(self.marks.len() - 1)
    }

    /// Sync phase for a normalised clip time.
    #[must_use]
    pub fn to_sync(&self, normalized_time: Fixed) -> Fixed {
        let t = rem(normalized_time, Fixed::ONE);
        let n = self.marks.len();
        let after = self.marks.partition_point(|m| *m <= t);
        let (k, offset) = if after == 0 {
            (n - 1, t + Fixed::ONE - self.marks[n - 1])
        } else {
            (after - 1, t - self.marks[after - 1])
        };
        let within = offset / self.segment_length(k);
        let k_fixed = Fixed::from_int(i32::try_from(k).unwrap_or(i32::MAX));
        rem((k_fixed + within) / self.count(), Fixed::ONE)
    }

    /// Normalised clip time for a sync phase.
    #[must_use]
    pub fn from_sync(&self, sync: Fixed) -> Fixed {
        let x = rem(sync, Fixed::ONE) * self.count();
        let k = self.segment_at(sync);
        let k_fixed = Fixed::from_int(i32::try_from(k).unwrap_or(i32::MAX));
        let within = (x - k_fixed).clamp(Fixed::ZERO, Fixed::ONE);
        rem(self.marks[k] + within * self.segment_length(k), Fixed::ONE)
    }
}

fn quat_of(v: &[Fixed]) -> Quat {
    Quat::new(v[0], v[1], v[2], v[3])
}

fn put_quat(v: &mut [Fixed], q: Quat) {
    v[0] = q.x;
    v[1] = q.y;
    v[2] = q.z;
    v[3] = q.w;
}

/// Linear interpolation of one key's value, exactly as the sampler does it
/// (rotations far apart go round the arc at constant speed).
fn mix(target: Target, a: &[Fixed], b: &[Fixed], u: Fixed, out: &mut [Fixed; 4]) {
    if target == Target::Rotation {
        let q = math::nlerp_or_slerp(quat_of(a), quat_of(b), u, crate::clip::NLERP_MIN_DOT);
        *out = [q.x, q.y, q.z, q.w];
    } else {
        for i in 0..3 {
            out[i] = math::lerp(a[i], b[i], u);
        }
    }
}

/// Largest component difference between a key and a candidate value.
fn key_error(target: Target, key: &[Fixed], candidate: &[Fixed]) -> Fixed {
    let width = target.width();
    let flip = target == Target::Rotation
        && math::quat_dot(quat_of(key), quat_of(candidate)) < Fixed::ZERO;
    let mut worst = Fixed::ZERO;
    for i in 0..width {
        let c = if flip { -candidate[i] } else { candidate[i] };
        worst = worst.max((key[i] - c).abs());
    }
    worst
}

fn reduce_channel(c: &mut RawChannel, tolerance: Fixed) {
    let width = c.target.width();
    let n = c.times.len();
    if n < 2 {
        return;
    }
    let keep: Vec<usize> = match c.interpolation {
        Interpolation::CubicSpline => {
            let step = width * 3;
            let first = c.values[width..width * 2].to_vec();
            let flat = c.values.chunks_exact(step).all(|k| {
                k[..width].iter().all(|t| t.abs() <= tolerance)
                    && k[width * 2..].iter().all(|t| t.abs() <= tolerance)
                    && key_error(c.target, &first, &k[width..width * 2]) <= tolerance
            });
            if !flat {
                return;
            }
            c.times.truncate(1);
            c.values.truncate(step);
            return;
        }
        Interpolation::Step => {
            let mut keep = vec![0];
            let mut last = 0;
            for i in 1..n {
                let a = &c.values[last * width..(last + 1) * width];
                let b = &c.values[i * width..(i + 1) * width];
                if key_error(c.target, a, b) > tolerance {
                    keep.push(i);
                    last = i;
                }
            }
            keep
        }
        Interpolation::Linear => {
            let value = |i: usize| &c.values[i * width..(i + 1) * width];
            let fits = |a: usize, b: usize| {
                let span = c.times[b] - c.times[a];
                (a + 1..b).all(|k| {
                    let u = (c.times[k] - c.times[a]) / span;
                    let mut mixed = [Fixed::ZERO; 4];
                    mix(c.target, value(a), value(b), u, &mut mixed);
                    key_error(c.target, value(k), &mixed[..width]) <= tolerance
                })
            };
            // Each kept key is the furthest one the line from the previous
            // kept key reaches. Testing every candidate end in turn costs
            // the square of a long span (a still joint keyed at 120 Hz), so
            // the end is found by doubling the span until it no longer fits
            // and then halving the gap: about `log n` fits per kept key, each
            // over at most twice the span it settles on.
            let mut keep = vec![0];
            let mut anchor = 0;
            while anchor + 2 < n {
                // `good` fits (the next key always does); `bad` does not, or
                // is past the end.
                let mut good = anchor + 1;
                let mut bad = n;
                let mut stride = 1;
                while good < n - 1 {
                    let probe = good.saturating_add(stride).min(n - 1);
                    if fits(anchor, probe) {
                        good = probe;
                        stride = stride.saturating_mul(2);
                    } else {
                        bad = probe;
                        break;
                    }
                }
                if bad == n {
                    // The line reaches the last key: one span finishes it.
                    break;
                }
                while bad - good > 1 {
                    let middle = good + (bad - good) / 2;
                    if fits(anchor, middle) {
                        good = middle;
                    } else {
                        bad = middle;
                    }
                }
                anchor = good;
                keep.push(anchor);
            }
            if key_error(c.target, value(anchor), value(n - 1)) > tolerance || keep.len() > 1 {
                keep.push(n - 1);
            }
            keep
        }
    };
    if keep.len() == n {
        return;
    }
    let mut times = Vec::with_capacity(keep.len());
    let mut values = Vec::with_capacity(keep.len() * width);
    for i in keep {
        times.push(c.times[i]);
        values.extend_from_slice(&c.values[i * width..(i + 1) * width]);
    }
    c.times = times;
    c.values = values;
}

/// Rescales cubic tangents after key times moved, then drops keys whose
/// times collapsed together.
fn retime(
    times: &mut Vec<Fixed>,
    values: &mut Vec<Fixed>,
    width: usize,
    interpolation: Interpolation,
    map: &dyn Fn(Fixed) -> Fixed,
) {
    let old = times.clone();
    for t in times.iter_mut() {
        *t = map(*t);
    }
    if interpolation == Interpolation::CubicSpline {
        let step = width * 3;
        for k in 0..old.len() {
            let ratio = |a: usize, b: usize| {
                let new_dt = times[b] - times[a];
                if new_dt > Fixed::ZERO {
                    (old[b] - old[a]) / new_dt
                } else {
                    Fixed::ONE
                }
            };
            if k > 0 {
                let r = ratio(k - 1, k);
                for v in &mut values[k * step..k * step + width] {
                    *v *= r;
                }
            }
            if k + 1 < old.len() {
                let r = ratio(k, k + 1);
                for v in &mut values[k * step + width * 2..(k + 1) * step] {
                    *v *= r;
                }
            }
        }
    }
    let stride = crate::clip::stride(width, interpolation);
    // Lenient validation only fails on empty or mismatched arrays, and
    // retiming keeps both intact.
    let kept = validate_keys(times, values, stride, true);
    debug_assert!(kept.is_ok(), "retiming keeps the key arrays consistent");
}

impl Clip {
    fn motion_delta(&self, config: &RootMotion, from: Fixed, to: Fixed) -> Transform3 {
        let at =
            |time: Fixed| config.motion_of(&self.joint_transform(config.joint, time, config.rest));
        math::rigid_mul(math::rigid_inverse(at(from)), at(to))
    }

    /// The root's extracted movement between two playback times, expressed
    /// in the root's frame at `from` — multiply it onto the character's
    /// transform. Times are unwrapped playback seconds; `loop_mode` says
    /// how they map onto the clip, and every whole loop in between is
    /// counted. Components the clip does not animate are taken from
    /// `config.rest`, as they are in an evaluated pose. Any times are
    /// accepted.
    #[must_use]
    pub fn root_motion(
        &self,
        config: &RootMotion,
        from: Fixed,
        to: Fixed,
        loop_mode: LoopMode,
    ) -> Transform3 {
        let d = self.duration();
        if d <= Fixed::ZERO {
            return Transform3::IDENTITY;
        }
        if loop_mode != LoopMode::Loop {
            return self.motion_delta(config, loop_mode.wrap(from, d), loop_mode.wrap(to, d));
        }
        if to < from {
            return math::rigid_inverse(self.root_motion(config, to, from, loop_mode));
        }
        let first_cycle = from.to_bits().div_euclid(d.to_bits());
        let last_cycle = to.to_bits().div_euclid(d.to_bits());
        let (a, b) = (rem(from, d), rem(to, d));
        if first_cycle == last_cycle {
            return self.motion_delta(config, a, b);
        }
        let mut out = self.motion_delta(config, a, d);
        // Whole loops in between, however many: the cycle raised to that
        // power by repeated squaring.
        let mut whole = last_cycle.saturating_sub(first_cycle).saturating_sub(1);
        let mut power = self.motion_delta(config, Fixed::ZERO, d);
        while whole > 0 {
            if whole & 1 == 1 {
                out = math::rigid_mul(out, power);
            }
            power = math::rigid_mul(power, power);
            whole >>= 1;
        }
        math::rigid_mul(out, self.motion_delta(config, Fixed::ZERO, b))
    }

    /// Converts the clip to an additive one: every key becomes its
    /// difference from `reference` (translation subtracted, rotation
    /// expressed relative to the reference rotation, scale divided).
    ///
    /// Sample the result into an identity pose and apply it with
    /// [`crate::add`].
    #[must_use]
    pub fn to_additive(&self, reference: &Pose) -> Clip {
        let mut channels = self.raw_channels();
        for c in &mut channels {
            let r = reference
                .joints()
                .get(usize::from(c.joint))
                .copied()
                .unwrap_or(Trs::IDENTITY);
            let width = c.target.width();
            let cubic = c.interpolation == Interpolation::CubicSpline;
            let inverse = math::quat_conj(r.rotation);
            for (i, v) in c.values.chunks_exact_mut(width).enumerate() {
                let is_value = !cubic || i % 3 == 1;
                match c.target {
                    Target::Translation => {
                        if is_value {
                            v[0] -= r.translation.x;
                            v[1] -= r.translation.y;
                            v[2] -= r.translation.z;
                        }
                    }
                    Target::Rotation => put_quat(v, math::quat_mul(inverse, quat_of(v))),
                    Target::Scale => {
                        for (s, d) in v.iter_mut().zip([r.scale.x, r.scale.y, r.scale.z]) {
                            if d != Fixed::ZERO {
                                *s /= d;
                            }
                        }
                    }
                }
            }
        }
        Clip::assemble(
            self.name.clone(),
            self.joint_count,
            Some(self.duration),
            true,
            channels,
            self.raw_curves(),
            self.events.clone(),
        )
    }

    /// Removes keys that interpolation reproduces within `tolerance`.
    /// Linear and step channels lose redundant keys; a cubic channel is
    /// only collapsed when it is constant. Channels that end up constant
    /// keep a single key.
    #[must_use]
    pub fn reduced(&self, tolerance: &Tolerance) -> Clip {
        let mut channels = self.raw_channels();
        for c in &mut channels {
            let t = match c.target {
                Target::Translation => tolerance.translation,
                Target::Rotation => tolerance.rotation,
                Target::Scale => tolerance.scale,
            };
            reduce_channel(c, t);
        }
        Clip::assemble(
            self.name.clone(),
            self.joint_count,
            Some(self.duration),
            self.additive,
            channels,
            self.raw_curves(),
            self.events.clone(),
        )
    }

    /// Rounds every key value to `fraction_bits` fractional bits (1 to 16).
    /// Fewer bits make the binary encoding smaller: it stores each channel
    /// at the narrowest width its values need.
    #[must_use]
    pub fn quantised(&self, fraction_bits: u32) -> Clip {
        let shift = 16 - fraction_bits.clamp(1, 16);
        let mut out = self.clone();
        if shift > 0 {
            let half = 1i64 << (shift - 1);
            for v in &mut out.values {
                let raw = v.to_bits();
                if let Some(biased) = raw.checked_add(half) {
                    *v = Fixed::from_bits((biased >> shift) << shift);
                }
            }
        }
        out
    }

    /// Bakes a time warp into the clip: sampling the result at playback
    /// time `p` gives what the original shows at `warp.apply(p)`. Exact at
    /// keys; between keys the warp is followed only as closely as the key
    /// spacing allows.
    #[must_use]
    pub fn warped(&self, warp: &TimeWarp) -> Clip {
        let d = self.duration;
        if d <= Fixed::ZERO {
            return self.clone();
        }
        let map = |t: Fixed| warp.inverse(t / d) * d;
        let mut channels = self.raw_channels();
        for c in &mut channels {
            retime(
                &mut c.times,
                &mut c.values,
                c.target.width(),
                c.interpolation,
                &map,
            );
        }
        let mut curves = self.raw_curves();
        for c in &mut curves {
            retime(&mut c.times, &mut c.values, 1, c.interpolation, &map);
        }
        let events = self
            .events
            .iter()
            .map(|e| ClipEvent {
                time: map(e.time.min(d)),
                name: e.name.clone(),
                value: e.value,
            })
            .collect();
        Clip::assemble(
            self.name.clone(),
            self.joint_count,
            Some(d),
            self.additive,
            channels,
            curves,
            events,
        )
    }
}

/// Appends one key to a track being rebuilt. A cubic key's tangents are
/// both `slope`.
fn push_key(
    values: &mut Vec<Fixed>,
    width: usize,
    interpolation: Interpolation,
    value: &[Fixed; 4],
    slope: &[Fixed; 4],
) {
    if interpolation == Interpolation::CubicSpline {
        values.extend_from_slice(&slope[..width]);
        values.extend_from_slice(&value[..width]);
        values.extend_from_slice(&slope[..width]);
    } else {
        values.extend_from_slice(&value[..width]);
    }
}

impl Clip {
    /// Rebuilds one track over `start..=end`, re-based to start at zero:
    /// the keys strictly inside are kept and exact boundary keys are added.
    fn trim_track(
        &self,
        values: usize,
        time_set: usize,
        width: usize,
        interpolation: Interpolation,
        start: Fixed,
        end: Fixed,
    ) -> (Vec<Fixed>, Vec<Fixed>) {
        let times = self.set_times(time_set);
        let stride = crate::clip::stride(width, interpolation);
        let mut out_times = Vec::new();
        let mut out_values = Vec::new();
        let (value, slope) = self.track_value(values, time_set, width, interpolation, start);
        out_times.push(Fixed::ZERO);
        push_key(&mut out_values, width, interpolation, &value, &slope);
        for (k, t) in times.iter().enumerate() {
            if *t > start && *t < end {
                out_times.push(*t - start);
                out_values.extend_from_slice(
                    &self.values[values + k * stride..values + (k + 1) * stride],
                );
            }
        }
        if end > start {
            let (value, slope) = self.track_value(values, time_set, width, interpolation, end);
            out_times.push(end - start);
            push_key(&mut out_values, width, interpolation, &value, &slope);
        }
        (out_times, out_values)
    }

    /// The part of the clip between `start` and `end` seconds as a clip of
    /// its own, starting at zero: how one long take becomes a set of
    /// actions. Keys inside the range are kept as they are and boundary
    /// keys are computed exactly (for cubic splines, with the spline's own
    /// slope there). Events and curves are cut the same way. The range is
    /// held within the clip, and an `end` before `start` gives a clip of no
    /// length.
    #[must_use]
    pub fn trimmed(&self, start: Fixed, end: Fixed) -> Clip {
        let start = start.clamp(Fixed::ZERO, self.duration);
        let end = end.clamp(start, self.duration);
        let channels = self
            .channels
            .iter()
            .map(|c| {
                let (times, values) = self.trim_track(
                    c.values,
                    c.time_set,
                    c.target.width(),
                    c.interpolation,
                    start,
                    end,
                );
                RawChannel {
                    joint: c.joint,
                    target: c.target,
                    interpolation: c.interpolation,
                    times,
                    values,
                }
            })
            .collect();
        let curves = self
            .curves
            .iter()
            .map(|c| {
                let (times, values) =
                    self.trim_track(c.values, c.time_set, 1, c.interpolation, start, end);
                crate::clip::RawCurve {
                    name: c.name.clone(),
                    interpolation: c.interpolation,
                    times,
                    values,
                }
            })
            .collect();
        let events = self
            .events
            .iter()
            .filter(|e| e.time >= start && e.time <= end)
            .map(|e| ClipEvent {
                time: e.time - start,
                name: e.name.clone(),
                value: e.value,
            })
            .collect();
        Clip::assemble(
            self.name.clone(),
            self.joint_count,
            Some(end - start),
            self.additive,
            channels,
            curves,
            events,
        )
    }

    /// The clip re-keyed at a fixed rate with linear interpolation: every
    /// track gets a key every `1 / rate` seconds plus one at the end.
    ///
    /// Those tracks then share one time array, which is the cheapest form
    /// to sample, and splines become plain keys. Step tracks are left as
    /// they are, since a ramp between samples is not what they mean.
    /// Follow with [`Self::reduced`] to drop what the higher rate did not
    /// need. A rate of zero or less returns the clip unchanged.
    ///
    /// # Errors
    ///
    /// [`AnimError::InvalidParameter`] if the clip is long enough, at this
    /// rate, to need more than [`MAX_RESAMPLE_KEYS`] keys in a track, or
    /// more than [`MAX_RESAMPLE_TOTAL_KEYS`] over all the tracks it bakes.
    /// Nothing large is allocated before the check.
    pub fn resampled(&self, rate: Fixed) -> Result<Clip, AnimError> {
        if rate <= Fixed::ZERO || self.duration <= Fixed::ZERO {
            return Ok(self.clone());
        }
        let baked = self
            .channels
            .iter()
            .map(|c| c.interpolation)
            .chain(self.curves.iter().map(|c| c.interpolation))
            .filter(|i| *i != Interpolation::Step)
            .count();
        let times = uniform_times(self.duration, rate, baked)?;
        let bake = |values: usize, time_set: usize, width: usize, interpolation: Interpolation| {
            let mut out = Vec::with_capacity(times.len() * width);
            for t in &times {
                let (value, _) = self.track_value(values, time_set, width, interpolation, *t);
                out.extend_from_slice(&value[..width]);
            }
            out
        };
        let mut channels = self.raw_channels();
        for (raw, c) in channels.iter_mut().zip(&self.channels) {
            if c.interpolation != Interpolation::Step {
                raw.values = bake(c.values, c.time_set, c.target.width(), c.interpolation);
                raw.times.clone_from(&times);
                raw.interpolation = Interpolation::Linear;
            }
        }
        let mut curves = self.raw_curves();
        for (raw, c) in curves.iter_mut().zip(&self.curves) {
            if c.interpolation != Interpolation::Step {
                raw.values = bake(c.values, c.time_set, 1, c.interpolation);
                raw.times.clone_from(&times);
                raw.interpolation = Interpolation::Linear;
            }
        }
        Ok(Clip::assemble(
            self.name.clone(),
            self.joint_count,
            Some(self.duration),
            self.additive,
            channels,
            curves,
            self.events.clone(),
        ))
    }
}

/// The most keys per track that [`Clip::resampled`] and
/// [`crate::MirrorMap::mirror_clip`] will produce. A clip's duration can
/// come from a file, so the work it can ask for has to have a ceiling.
pub const MAX_RESAMPLE_KEYS: usize = 1 << 16;

/// The most keys [`Clip::resampled`] and [`crate::MirrorMap::mirror_clip`]
/// will produce over all the tracks they bake together (1 048 576). The
/// track count can come from a file too, so the per-track limit alone does
/// not bound the memory; this one holds the whole operation to about 80 MB
/// at most (a rotation key is 40 bytes while it is made and 32 in the
/// clip). At 30 keys a second it allows, for example, 180 tracks for three
/// minutes; split a longer take with [`Clip::trimmed`] first.
pub const MAX_RESAMPLE_TOTAL_KEYS: usize = 1 << 20;

/// Key times every `1 / rate` seconds from zero up to, and always
/// including, `duration`; strictly increasing. Refuses, before allocating
/// anything, to produce more than [`MAX_RESAMPLE_KEYS`], or more than
/// [`MAX_RESAMPLE_TOTAL_KEYS`] once baked into `tracks` tracks.
pub(crate) fn uniform_times(
    duration: Fixed,
    rate: Fixed,
    tracks: usize,
) -> Result<Vec<Fixed>, AnimError> {
    const TOO_MANY: AnimError = AnimError::InvalidParameter(
        "resampling would need more than MAX_RESAMPLE_KEYS keys in a track",
    );
    const TOO_MANY_IN_ALL: AnimError = AnimError::InvalidParameter(
        "resampling would need more than MAX_RESAMPLE_TOTAL_KEYS keys in all",
    );
    let duration = duration.max(Fixed::ZERO);
    let rate = rate.max(Fixed::EPSILON);
    // Keys before the final one: every multiple of the step below the end.
    // With the final key that is at most `steps + 2`.
    let steps = (i128::from(duration.to_bits()) * i128::from(rate.to_bits())) >> 32;
    let Some((steps, keys)) = i32::try_from(steps)
        .ok()
        .and_then(|s| Some((s, usize::try_from(s).ok()?.checked_add(2)?)))
        .filter(|(_, keys)| *keys <= MAX_RESAMPLE_KEYS)
    else {
        return Err(TOO_MANY);
    };
    if keys.saturating_mul(tracks) > MAX_RESAMPLE_TOTAL_KEYS {
        return Err(TOO_MANY_IN_ALL);
    }
    let mut times: Vec<Fixed> = Vec::with_capacity(keys);
    for frame in 0..=steps {
        let t = Fixed::from_int(frame).div_or(rate, duration);
        if t >= duration {
            break;
        }
        if times.last().is_none_or(|last| t > *last) {
            times.push(t);
        }
    }
    times.push(duration);
    Ok(times)
}
