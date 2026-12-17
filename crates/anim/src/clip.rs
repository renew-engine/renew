//! Animation clips: keyframed joint channels, scalar curves and timed
//! events, and the sampler that turns a time into a pose.
//!
//! Key times are pooled: channels that share a time array (the common case
//! for imported clips) share one entry, so locating the current segment is
//! done once per distinct time array rather than once per channel.

use std::collections::BTreeSet;

use renew_fixed::{Fixed, Quat, Vec3};

use crate::error::AnimError;
use crate::math::{self, Fnv, Trs};
use crate::skeleton::Pose;

/// How a channel's value moves between two keys. The semantics are glTF's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Interpolation {
    /// Holds the earlier key's value until the next key.
    Step,
    /// Straight-line blend; rotations take the shorter arc.
    Linear,
    /// Cubic Hermite spline. Each key stores an in-tangent, a value and an
    /// out-tangent, in that order; tangents are per second.
    CubicSpline,
}

/// What happens when playback time runs past a clip's end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LoopMode {
    /// Holds the first or last frame.
    Clamp,
    /// Starts again from the beginning.
    Loop,
    /// Plays forwards, then backwards, and repeats.
    PingPong,
}

impl LoopMode {
    /// Maps an unbounded playback time onto `0..=duration`.
    #[must_use]
    pub fn wrap(self, time: Fixed, duration: Fixed) -> Fixed {
        if duration <= Fixed::ZERO {
            return Fixed::ZERO;
        }
        match self {
            Self::Clamp => time.clamp(Fixed::ZERO, duration),
            Self::Loop => rem(time, duration),
            Self::PingPong => {
                let period = duration + duration;
                let m = rem(time, period);
                if m > duration { period - m } else { m }
            }
        }
    }
}

/// Euclidean remainder for a positive modulus.
pub(crate) fn rem(a: Fixed, modulus: Fixed) -> Fixed {
    Fixed::from_bits(a.to_bits().rem_euclid(modulus.to_bits()))
}

/// Which part of a joint's transform a channel drives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Target {
    Translation,
    Rotation,
    Scale,
}

impl Target {
    /// Scalars per value.
    pub(crate) const fn width(self) -> usize {
        match self {
            Self::Rotation => 4,
            Self::Translation | Self::Scale => 3,
        }
    }
}

/// Scalars per key for a value of `width` scalars.
pub(crate) const fn stride(width: usize, interpolation: Interpolation) -> usize {
    match interpolation {
        Interpolation::CubicSpline => width * 3,
        Interpolation::Step | Interpolation::Linear => width,
    }
}

/// A run of key times inside the pooled time array.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TimeSet {
    pub(crate) start: usize,
    pub(crate) len: usize,
}

/// One animated component of one joint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Channel {
    pub(crate) joint: u16,
    pub(crate) target: Target,
    pub(crate) interpolation: Interpolation,
    pub(crate) time_set: usize,
    pub(crate) values: usize,
}

/// A named scalar track.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Curve {
    pub(crate) name: String,
    pub(crate) interpolation: Interpolation,
    pub(crate) time_set: usize,
    pub(crate) values: usize,
}

/// A channel with its own key arrays: the editable form clips are assembled
/// from and taken apart into.
#[derive(Clone, Debug)]
pub(crate) struct RawChannel {
    pub(crate) joint: u16,
    pub(crate) target: Target,
    pub(crate) interpolation: Interpolation,
    pub(crate) times: Vec<Fixed>,
    pub(crate) values: Vec<Fixed>,
}

/// A curve with its own key arrays.
#[derive(Clone, Debug)]
pub(crate) struct RawCurve {
    pub(crate) name: String,
    pub(crate) interpolation: Interpolation,
    pub(crate) times: Vec<Fixed>,
    pub(crate) values: Vec<Fixed>,
}

/// Something that happens at a moment in a clip: a footstep, a hit frame,
/// a sync marker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipEvent {
    /// Seconds from the start of the clip.
    pub time: Fixed,
    /// What the event is; the meaning belongs to the game.
    pub name: String,
    /// A free payload.
    pub value: Fixed,
}

/// Where a time falls within a time set.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Segment {
    key: usize,
    next: usize,
    u: Fixed,
    dt: Fixed,
}

/// Finds the segment containing `time`, starting the search at `hint`.
#[inline]
fn locate(times: &[Fixed], time: Fixed, hint: usize) -> Segment {
    // An empty slice has no segments either, and falls into the one-key case.
    let last = times.len().saturating_sub(1);
    if last == 0 || time <= times[0] {
        return Segment::default();
    }
    if time >= times[last] {
        return Segment {
            key: last,
            next: last,
            u: Fixed::ZERO,
            dt: Fixed::ZERO,
        };
    }
    let search = || times.partition_point(|t| *t <= time).saturating_sub(1);
    let mut key = hint.min(last - 1);
    if times[key] > time {
        key = search();
    } else {
        let mut steps = 0;
        while times[key + 1] <= time {
            key += 1;
            steps += 1;
            if steps == 4 {
                key = search();
                break;
            }
        }
    }
    let dt = times[key + 1] - times[key];
    let offset = (time - times[key]).to_bits();
    let u = if offset < (1 << 46) && dt.to_bits() > 0 {
        Fixed::from_bits((offset << 16) / dt.to_bits())
    } else {
        (time - times[key]) / dt
    };
    Segment {
        key,
        next: key + 1,
        u,
        dt,
    }
}

/// Hermite basis weights for a segment; the tangent weights include the
/// segment's duration.
struct Hermite {
    p0: Fixed,
    m0: Fixed,
    p1: Fixed,
    m1: Fixed,
}

impl Hermite {
    fn new(u: Fixed, dt: Fixed) -> Self {
        let u2 = u * u;
        let u3 = u2 * u;
        let two = Fixed::from_int(2);
        let three = Fixed::from_int(3);
        Self {
            p0: two * u3 - three * u2 + Fixed::ONE,
            m0: (u3 - two * u2 + u) * dt,
            p1: three * u2 - two * u3,
            m1: (u3 - u2) * dt,
        }
    }

    fn eval(&self, p0: Fixed, m0: Fixed, p1: Fixed, m1: Fixed) -> Fixed {
        self.p0 * p0 + self.m0 * m0 + self.p1 * p1 + self.m1 * m1
    }
}

/// Below this four-component dot, keys are far enough apart that a
/// normalised lerp's speed error shows, and a true slerp is used instead.
pub(crate) const NLERP_MIN_DOT: Fixed = Fixed::from_ratio(955, 1000);

#[inline]
fn vec3_at(v: &[Fixed], i: usize) -> Vec3 {
    Vec3::new(v[i], v[i + 1], v[i + 2])
}

#[inline]
fn quat_at(v: &[Fixed], i: usize) -> Quat {
    Quat::new(v[i], v[i + 1], v[i + 2], v[i + 3])
}

#[inline]
fn sample_scalar(v: &[Fixed], interpolation: Interpolation, seg: Segment) -> Fixed {
    match interpolation {
        Interpolation::Step => v[seg.key],
        Interpolation::Linear => {
            if seg.key == seg.next {
                v[seg.key]
            } else {
                math::lerp(v[seg.key], v[seg.next], seg.u)
            }
        }
        Interpolation::CubicSpline => {
            if seg.key == seg.next {
                v[seg.key * 3 + 1]
            } else {
                Hermite::new(seg.u, seg.dt).eval(
                    v[seg.key * 3 + 1],
                    v[seg.key * 3 + 2],
                    v[seg.next * 3 + 1],
                    v[seg.next * 3],
                )
            }
        }
    }
}

#[inline]
fn sample_vec3(v: &[Fixed], interpolation: Interpolation, seg: Segment) -> Vec3 {
    match interpolation {
        Interpolation::Step => vec3_at(v, seg.key * 3),
        Interpolation::Linear => {
            let a = vec3_at(v, seg.key * 3);
            if seg.key == seg.next {
                a
            } else {
                math::lerp3(a, vec3_at(v, seg.next * 3), seg.u)
            }
        }
        Interpolation::CubicSpline => {
            let a = vec3_at(v, seg.key * 9 + 3);
            if seg.key == seg.next {
                return a;
            }
            let h = Hermite::new(seg.u, seg.dt);
            let m0 = vec3_at(v, seg.key * 9 + 6);
            let b = vec3_at(v, seg.next * 9 + 3);
            let m1 = vec3_at(v, seg.next * 9);
            Vec3::new(
                h.eval(a.x, m0.x, b.x, m1.x),
                h.eval(a.y, m0.y, b.y, m1.y),
                h.eval(a.z, m0.z, b.z, m1.z),
            )
        }
    }
}

#[inline]
fn unit(q: Quat) -> Quat {
    math::normalize_raw([q.x.to_bits(), q.y.to_bits(), q.z.to_bits(), q.w.to_bits()])
}

#[inline]
fn sample_quat(v: &[Fixed], interpolation: Interpolation, seg: Segment) -> Quat {
    match interpolation {
        Interpolation::Step => unit(quat_at(v, seg.key * 4)),
        Interpolation::Linear => {
            let a = quat_at(v, seg.key * 4);
            if seg.key == seg.next {
                return unit(a);
            }
            let b = quat_at(v, seg.next * 4);
            math::nlerp_or_slerp(a, b, seg.u, NLERP_MIN_DOT)
        }
        Interpolation::CubicSpline => {
            let a = quat_at(v, seg.key * 12 + 4);
            if seg.key == seg.next {
                return unit(a);
            }
            let h = Hermite::new(seg.u, seg.dt);
            let m0 = quat_at(v, seg.key * 12 + 8);
            let b = quat_at(v, seg.next * 12 + 4);
            let m1 = quat_at(v, seg.next * 12);
            unit(Quat::new(
                h.eval(a.x, m0.x, b.x, m1.x),
                h.eval(a.y, m0.y, b.y, m1.y),
                h.eval(a.z, m0.z, b.z, m1.z),
                h.eval(a.w, m0.w, b.w, m1.w),
            ))
        }
    }
}

/// Remembers where the last sample landed in each of a clip's time arrays,
/// so playing forwards costs O(1) per array instead of a search.
///
/// One per playing instance of a clip. Purely an accelerator: it never
/// changes what a sample returns.
#[derive(Clone, Debug, Default)]
pub struct ClipCursor {
    segments: Vec<Segment>,
}

impl ClipCursor {
    /// A cursor sized for `clip`.
    #[must_use]
    pub fn new(clip: &Clip) -> Self {
        Self {
            segments: vec![Segment::default(); clip.time_sets.len()],
        }
    }

    /// Forgets the remembered positions.
    pub fn reset(&mut self) {
        self.segments.fill(Segment::default());
    }
}

/// A keyframed animation for one skeleton layout.
///
/// Immutable once built, shared by every character that plays it. Channels
/// address joints by index; a joint or component without a channel is simply
/// not written when the clip is sampled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clip {
    pub(crate) name: String,
    pub(crate) joint_count: usize,
    pub(crate) duration: Fixed,
    pub(crate) additive: bool,
    pub(crate) times: Vec<Fixed>,
    pub(crate) time_sets: Vec<TimeSet>,
    pub(crate) values: Vec<Fixed>,
    pub(crate) channels: Vec<Channel>,
    pub(crate) curves: Vec<Curve>,
    pub(crate) events: Vec<ClipEvent>,
}

impl Clip {
    /// Builds a clip from validated parts. `duration` of `None` means "the
    /// last key or event".
    pub(crate) fn assemble(
        name: String,
        joint_count: usize,
        duration: Option<Fixed>,
        additive: bool,
        mut channels: Vec<RawChannel>,
        curves: Vec<RawCurve>,
        mut events: Vec<ClipEvent>,
    ) -> Clip {
        channels.sort_by_key(|c| (c.joint, c.target));
        events.sort_by_key(|e| e.time);
        // Reserved exactly, so that a large clip (a resampled take) does not
        // keep up to as much again in spare capacity for as long as it lives.
        let value_count = channels
            .iter()
            .map(|c| c.values.len())
            .chain(curves.iter().map(|c| c.values.len()))
            .fold(0usize, usize::saturating_add);
        let mut clip = Clip {
            name,
            joint_count,
            duration: Fixed::ZERO,
            additive,
            times: Vec::new(),
            time_sets: Vec::new(),
            values: Vec::with_capacity(value_count),
            channels: Vec::with_capacity(channels.len()),
            curves: Vec::with_capacity(curves.len()),
            events,
        };
        let mut end = clip.events.last().map_or(Fixed::ZERO, |e| e.time);
        for c in channels {
            end = end.max(c.times.last().copied().unwrap_or(Fixed::ZERO));
            let time_set = clip.intern_times(&c.times);
            let values = clip.values.len();
            clip.values.extend_from_slice(&c.values);
            clip.channels.push(Channel {
                joint: c.joint,
                target: c.target,
                interpolation: c.interpolation,
                time_set,
                values,
            });
        }
        for c in curves {
            end = end.max(c.times.last().copied().unwrap_or(Fixed::ZERO));
            let time_set = clip.intern_times(&c.times);
            let values = clip.values.len();
            clip.values.extend_from_slice(&c.values);
            clip.curves.push(Curve {
                name: c.name,
                interpolation: c.interpolation,
                time_set,
                values,
            });
        }
        clip.duration = duration.unwrap_or(end).max(Fixed::ZERO);
        clip
    }

    fn intern_times(&mut self, times: &[Fixed]) -> usize {
        for (i, set) in self.time_sets.iter().enumerate().rev().take(16) {
            if self.times[set.start..set.start + set.len] == *times {
                return i;
            }
        }
        self.time_sets.push(TimeSet {
            start: self.times.len(),
            len: times.len(),
        });
        self.times.extend_from_slice(times);
        self.time_sets.len() - 1
    }

    /// The clip's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Length in seconds.
    #[must_use]
    pub fn duration(&self) -> Fixed {
        self.duration
    }

    /// The joint count of the skeleton layout this clip was built for.
    #[must_use]
    pub fn joint_count(&self) -> usize {
        self.joint_count
    }

    /// Whether the clip stores differences from a reference pose rather
    /// than absolute transforms.
    #[must_use]
    pub fn is_additive(&self) -> bool {
        self.additive
    }

    /// Number of animated joint components.
    #[must_use]
    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }

    /// Total number of keys, summed over every channel (channels that
    /// share a time array each count its keys).
    #[must_use]
    pub fn key_count(&self) -> usize {
        self.channels
            .iter()
            .map(|c| self.time_sets[c.time_set].len)
            .sum()
    }

    pub(crate) fn set_times(&self, set: usize) -> &[Fixed] {
        let s = self.time_sets[set];
        &self.times[s.start..s.start + s.len]
    }

    #[inline]
    fn write(&self, ch: &Channel, seg: Segment, joints: &mut [Trs]) {
        let Some(joint) = joints.get_mut(usize::from(ch.joint)) else {
            return;
        };
        let v = &self.values[ch.values..];
        match ch.target {
            Target::Translation => joint.translation = sample_vec3(v, ch.interpolation, seg),
            Target::Rotation => joint.rotation = sample_quat(v, ch.interpolation, seg),
            Target::Scale => joint.scale = sample_vec3(v, ch.interpolation, seg),
        }
    }

    /// Samples the clip at `time` (seconds, clamped to the clip) into
    /// `pose`, writing only the components the clip animates.
    ///
    /// Start from the rest pose (or the identity for an additive clip) if
    /// the clip does not animate everything. The cursor makes forward
    /// playback O(1) per time array; any time is still valid.
    pub fn sample(&self, time: Fixed, cursor: &mut ClipCursor, pose: &mut Pose) {
        if cursor.segments.len() != self.time_sets.len() {
            cursor
                .segments
                .resize(self.time_sets.len(), Segment::default());
        }
        for (set, seg) in self.time_sets.iter().zip(&mut cursor.segments) {
            *seg = locate(&self.times[set.start..set.start + set.len], time, seg.key);
        }
        let joints = pose.joints_mut();
        for ch in &self.channels {
            self.write(ch, cursor.segments[ch.time_set], joints);
        }
    }

    /// [`Self::sample`] without a cursor: each distinct time array is
    /// binary-searched.
    pub fn sample_at(&self, time: Fixed, pose: &mut Pose) {
        let joints = pose.joints_mut();
        let mut current = usize::MAX;
        let mut seg = Segment::default();
        for ch in &self.channels {
            if ch.time_set != current {
                current = ch.time_set;
                seg = locate(self.set_times(current), time, usize::MAX);
            }
            self.write(ch, seg, joints);
        }
    }

    /// One joint's transform at `time`; components the clip does not animate
    /// come from `fallback`.
    #[must_use]
    pub fn joint_transform(&self, joint: usize, time: Fixed, fallback: Trs) -> Trs {
        let mut out = [fallback];
        let first = self
            .channels
            .partition_point(|c| usize::from(c.joint) < joint);
        for ch in self.channels[first..]
            .iter()
            .take_while(|c| usize::from(c.joint) == joint)
        {
            let seg = locate(self.set_times(ch.time_set), time, usize::MAX);
            let local = Channel { joint: 0, ..*ch };
            self.write(&local, seg, &mut out);
        }
        out[0]
    }

    /// Number of scalar curves.
    #[must_use]
    pub fn curve_count(&self) -> usize {
        self.curves.len()
    }

    /// A curve's name; empty for an index out of range.
    #[must_use]
    pub fn curve_name(&self, curve: usize) -> &str {
        self.curves.get(curve).map_or("", |c| c.name.as_str())
    }

    /// The index of the curve with this name.
    #[must_use]
    pub fn find_curve(&self, name: &str) -> Option<usize> {
        self.curves.iter().position(|c| c.name == name)
    }

    /// A curve's value at `time`; zero for an index out of range.
    #[must_use]
    pub fn sample_curve(&self, curve: usize, time: Fixed) -> Fixed {
        let Some(c) = self.curves.get(curve) else {
            return Fixed::ZERO;
        };
        let seg = locate(self.set_times(c.time_set), time, usize::MAX);
        sample_scalar(&self.values[c.values..], c.interpolation, seg)
    }

    /// The clip's events, ordered by time.
    #[must_use]
    pub fn events(&self) -> &[ClipEvent] {
        &self.events
    }

    /// Appends to `out` the indices of events with `from < time <= to`
    /// (or `from <= time` when `include_from` is set, for the first update
    /// of a playback).
    pub fn events_between(&self, from: Fixed, to: Fixed, include_from: bool, out: &mut Vec<usize>) {
        let first = if include_from {
            self.events.partition_point(|e| e.time < from)
        } else {
            self.events.partition_point(|e| e.time <= from)
        };
        let end = self.events.partition_point(|e| e.time <= to);
        out.extend(first..end.max(first));
    }

    /// Takes the clip apart into channels that own their keys.
    pub(crate) fn raw_channels(&self) -> Vec<RawChannel> {
        self.channels
            .iter()
            .map(|c| {
                let times = self.set_times(c.time_set).to_vec();
                let len = times.len() * stride(c.target.width(), c.interpolation);
                RawChannel {
                    joint: c.joint,
                    target: c.target,
                    interpolation: c.interpolation,
                    times,
                    values: self.values[c.values..c.values + len].to_vec(),
                }
            })
            .collect()
    }

    /// Takes the clip's curves apart.
    pub(crate) fn raw_curves(&self) -> Vec<RawCurve> {
        self.curves
            .iter()
            .map(|c| {
                let times = self.set_times(c.time_set).to_vec();
                let len = times.len() * stride(1, c.interpolation);
                RawCurve {
                    name: c.name.clone(),
                    interpolation: c.interpolation,
                    times,
                    values: self.values[c.values..c.values + len].to_vec(),
                }
            })
            .collect()
    }

    /// FNV-1a over everything that affects sampling, events and curves.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut h = Fnv::new();
        h.str(&self.name);
        h.usize(self.joint_count);
        h.fixed(self.duration);
        h.u32(u32::from(self.additive));
        h.usize(self.times.len());
        for t in &self.times {
            h.fixed(*t);
        }
        h.usize(self.time_sets.len());
        for s in &self.time_sets {
            h.usize(s.start);
            h.usize(s.len);
        }
        h.usize(self.values.len());
        for v in &self.values {
            h.fixed(*v);
        }
        h.usize(self.channels.len());
        for c in &self.channels {
            h.u32(u32::from(c.joint));
            h.u32(c.target as u32);
            h.u32(c.interpolation as u32);
            h.usize(c.time_set);
            h.usize(c.values);
        }
        h.usize(self.curves.len());
        for c in &self.curves {
            h.str(&c.name);
            h.u32(c.interpolation as u32);
            h.usize(c.time_set);
            h.usize(c.values);
        }
        h.usize(self.events.len());
        for e in &self.events {
            h.fixed(e.time);
            h.str(&e.name);
            h.fixed(e.value);
        }
        h.finish()
    }
}

/// Checks a key array pair and, when `lenient`, drops keys whose time does
/// not advance (which float times can collapse into once quantised).
pub(crate) fn validate_keys(
    times: &mut Vec<Fixed>,
    values: &mut Vec<Fixed>,
    stride: usize,
    lenient: bool,
) -> Result<(), AnimError> {
    if times.is_empty() {
        return Err(AnimError::Empty);
    }
    let expected = times.len() * stride;
    if values.len() != expected {
        return Err(AnimError::LengthMismatch {
            expected,
            found: values.len(),
        });
    }
    if times[0] < Fixed::ZERO {
        if !lenient {
            return Err(AnimError::TimesNotIncreasing);
        }
        times[0] = Fixed::ZERO;
    }
    let mut kept = 1;
    for i in 1..times.len() {
        if times[i] > times[kept - 1] {
            if kept != i {
                times[kept] = times[i];
                values.copy_within(i * stride..(i + 1) * stride, kept * stride);
            }
            kept += 1;
        } else if !lenient {
            return Err(AnimError::TimesNotIncreasing);
        }
    }
    times.truncate(kept);
    values.truncate(kept * stride);
    Ok(())
}

/// Normalises the value quaternions of a rotation channel in place.
pub(crate) fn normalize_rotation_keys(values: &mut [Fixed], interpolation: Interpolation) {
    let (step, offset) = match interpolation {
        Interpolation::CubicSpline => (12, 4),
        Interpolation::Step | Interpolation::Linear => (4, 0),
    };
    for key in values.chunks_exact_mut(step) {
        let q = quat_at(key, offset).normalize();
        key[offset] = q.x;
        key[offset + 1] = q.y;
        key[offset + 2] = q.z;
        key[offset + 3] = q.w;
    }
}

/// Assembles a [`Clip`] from raw key arrays, so an importer can construct
/// clips without this crate knowing any file format.
///
/// The `_f32` methods are the importer boundary: they convert through
/// `renew_fixed` and tolerate key times that collapse together once
/// quantised. Value layout per key: 3 scalars for translation and scale,
/// 4 (`x, y, z, w`) for rotation; for [`Interpolation::CubicSpline`] three
/// times that — in-tangent, value, out-tangent.
#[derive(Clone, Debug)]
pub struct ClipBuilder {
    name: String,
    joint_count: usize,
    duration: Option<Fixed>,
    additive: bool,
    channels: Vec<RawChannel>,
    curves: Vec<RawCurve>,
    events: Vec<ClipEvent>,
    /// What is already animated, so that a duplicate is found in `log n`
    /// however many channels and curves an importer adds.
    channel_keys: BTreeSet<(u16, Target)>,
    curve_names: BTreeSet<String>,
}

impl ClipBuilder {
    /// Starts a clip for a skeleton layout of `joint_count` joints.
    #[must_use]
    pub fn new(name: &str, joint_count: usize) -> Self {
        Self {
            name: name.to_owned(),
            joint_count,
            duration: None,
            additive: false,
            channels: Vec::new(),
            curves: Vec::new(),
            events: Vec::new(),
            channel_keys: BTreeSet::new(),
            curve_names: BTreeSet::new(),
        }
    }

    /// Sets the length in seconds. Without this the clip ends at its last
    /// key or event.
    pub fn duration(&mut self, seconds: Fixed) -> &mut Self {
        self.duration = Some(seconds);
        self
    }

    /// Marks the clip as storing differences from a reference pose.
    pub fn additive(&mut self, additive: bool) -> &mut Self {
        self.additive = additive;
        self
    }

    fn push(
        &mut self,
        joint: usize,
        target: Target,
        interpolation: Interpolation,
        mut times: Vec<Fixed>,
        mut values: Vec<Fixed>,
        lenient: bool,
    ) -> Result<&mut Self, AnimError> {
        let out_of_range = AnimError::JointOutOfRange {
            joint,
            count: self.joint_count,
        };
        if joint >= self.joint_count {
            return Err(out_of_range);
        }
        let stored = u16::try_from(joint).map_err(|_| out_of_range)?;
        if self.channel_keys.contains(&(stored, target)) {
            return Err(AnimError::DuplicateChannel);
        }
        validate_keys(
            &mut times,
            &mut values,
            stride(target.width(), interpolation),
            lenient,
        )?;
        if target == Target::Rotation {
            normalize_rotation_keys(&mut values, interpolation);
        }
        self.channel_keys.insert((stored, target));
        self.channels.push(RawChannel {
            joint: stored,
            target,
            interpolation,
            times,
            values,
        });
        Ok(self)
    }

    /// Adds a translation channel for a joint.
    ///
    /// # Errors
    ///
    /// If the joint is out of range or already has this channel, the times
    /// are empty, negative or not strictly increasing, or the value count
    /// does not match (three values per key for a cubic spline).
    pub fn translation(
        &mut self,
        joint: usize,
        interpolation: Interpolation,
        times: &[Fixed],
        values: &[Vec3],
    ) -> Result<&mut Self, AnimError> {
        let flat = values.iter().flat_map(|v| [v.x, v.y, v.z]).collect();
        self.push(
            joint,
            Target::Translation,
            interpolation,
            times.to_vec(),
            flat,
            false,
        )
    }

    /// Adds a rotation channel for a joint. Values are normalised.
    ///
    /// # Errors
    ///
    /// As [`Self::translation`].
    pub fn rotation(
        &mut self,
        joint: usize,
        interpolation: Interpolation,
        times: &[Fixed],
        values: &[Quat],
    ) -> Result<&mut Self, AnimError> {
        let flat = values.iter().flat_map(|q| [q.x, q.y, q.z, q.w]).collect();
        self.push(
            joint,
            Target::Rotation,
            interpolation,
            times.to_vec(),
            flat,
            false,
        )
    }

    /// Adds a scale channel for a joint.
    ///
    /// # Errors
    ///
    /// As [`Self::translation`].
    pub fn scale(
        &mut self,
        joint: usize,
        interpolation: Interpolation,
        times: &[Fixed],
        values: &[Vec3],
    ) -> Result<&mut Self, AnimError> {
        let flat = values.iter().flat_map(|v| [v.x, v.y, v.z]).collect();
        self.push(
            joint,
            Target::Scale,
            interpolation,
            times.to_vec(),
            flat,
            false,
        )
    }

    /// Adds a translation channel from float arrays: `values` holds three
    /// scalars per key (nine for a cubic spline).
    ///
    /// # Errors
    ///
    /// As [`Self::translation`], except that keys whose times collapse
    /// together are dropped rather than refused.
    pub fn translation_f32(
        &mut self,
        joint: usize,
        interpolation: Interpolation,
        times: &[f32],
        values: &[f32],
    ) -> Result<&mut Self, AnimError> {
        self.push(
            joint,
            Target::Translation,
            interpolation,
            fixed_array(times),
            fixed_array(values),
            true,
        )
    }

    /// Adds a rotation channel from float arrays: `values` holds four
    /// scalars `x, y, z, w` per key (twelve for a cubic spline).
    ///
    /// # Errors
    ///
    /// As [`Self::translation_f32`].
    pub fn rotation_f32(
        &mut self,
        joint: usize,
        interpolation: Interpolation,
        times: &[f32],
        values: &[f32],
    ) -> Result<&mut Self, AnimError> {
        self.push(
            joint,
            Target::Rotation,
            interpolation,
            fixed_array(times),
            fixed_array(values),
            true,
        )
    }

    /// Adds a scale channel from float arrays, laid out like translation.
    ///
    /// # Errors
    ///
    /// As [`Self::translation_f32`].
    pub fn scale_f32(
        &mut self,
        joint: usize,
        interpolation: Interpolation,
        times: &[f32],
        values: &[f32],
    ) -> Result<&mut Self, AnimError> {
        self.push(
            joint,
            Target::Scale,
            interpolation,
            fixed_array(times),
            fixed_array(values),
            true,
        )
    }

    fn push_curve(
        &mut self,
        name: &str,
        interpolation: Interpolation,
        mut times: Vec<Fixed>,
        mut values: Vec<Fixed>,
        lenient: bool,
    ) -> Result<&mut Self, AnimError> {
        if self.curve_names.contains(name) {
            return Err(AnimError::DuplicateChannel);
        }
        validate_keys(&mut times, &mut values, stride(1, interpolation), lenient)?;
        self.curve_names.insert(name.to_owned());
        self.curves.push(RawCurve {
            name: name.to_owned(),
            interpolation,
            times,
            values,
        });
        Ok(self)
    }

    /// Adds a named scalar curve: a blend-shape weight, a foot-contact
    /// flag, a camera field of view — anything the game wants animated in
    /// step with the joints.
    ///
    /// # Errors
    ///
    /// If the name is taken, or the keys are invalid as in
    /// [`Self::translation`].
    pub fn curve(
        &mut self,
        name: &str,
        interpolation: Interpolation,
        times: &[Fixed],
        values: &[Fixed],
    ) -> Result<&mut Self, AnimError> {
        self.push_curve(name, interpolation, times.to_vec(), values.to_vec(), false)
    }

    /// [`Self::curve`] from float arrays.
    ///
    /// # Errors
    ///
    /// As [`Self::curve`], except that keys whose times collapse together
    /// are dropped rather than refused.
    pub fn curve_f32(
        &mut self,
        name: &str,
        interpolation: Interpolation,
        times: &[f32],
        values: &[f32],
    ) -> Result<&mut Self, AnimError> {
        self.push_curve(
            name,
            interpolation,
            fixed_array(times),
            fixed_array(values),
            true,
        )
    }

    /// Adds an event at `time` seconds. Negative times are moved to zero.
    pub fn event(&mut self, time: Fixed, name: &str, value: Fixed) -> &mut Self {
        self.events.push(ClipEvent {
            time: time.max(Fixed::ZERO),
            name: name.to_owned(),
            value,
        });
        self
    }

    /// Finishes the clip.
    ///
    /// # Errors
    ///
    /// If an explicit duration is negative.
    pub fn build(self) -> Result<Clip, AnimError> {
        if self.duration.is_some_and(|d| d < Fixed::ZERO) {
            return Err(AnimError::InvalidParameter("duration is negative"));
        }
        Ok(Clip::assemble(
            self.name,
            self.joint_count,
            self.duration,
            self.additive,
            self.channels,
            self.curves,
            self.events,
        ))
    }
}

/// Converts importer floats at the boundary.
fn fixed_array(values: &[f32]) -> Vec<Fixed> {
    values.iter().map(|v| Fixed::from_f32(*v)).collect()
}

impl Clip {
    /// Events met going from clip time `a` to clip time `b` (no wrapping),
    /// in the order they are met. The end point counts as met; the
    /// starting point only when `include_a` is set.
    fn span(&self, a: Fixed, b: Fixed, include_a: bool, out: &mut Vec<usize>) {
        let before = |t: Fixed| self.events.partition_point(|e| e.time < t);
        let through = |t: Fixed| self.events.partition_point(|e| e.time <= t);
        if a < b {
            let first = if include_a { before(a) } else { through(a) };
            out.extend(first..through(b).max(first));
        } else if a > b {
            let first = before(b);
            let end = if include_a { through(a) } else { before(a) };
            out.extend((first..end.max(first)).rev());
        } else if include_a {
            out.extend(before(a)..through(a));
        }
    }

    /// Appends to `out` the indices of the events passed while playback
    /// time moved from `from` to `to` (unwrapped seconds) under
    /// `loop_mode`, in the order they were passed.
    ///
    /// A span is half-open: it covers `(from, to]` going forwards and
    /// `[to, from)` going backwards, so an event fires when playback
    /// reaches or passes it, and the point playback started from does not
    /// fire unless `include_from` is set. Consecutive spans, in either
    /// direction and across a change of direction, therefore report every
    /// crossing exactly once, wherever the spans happen to end.
    ///
    /// Looping: an event at the very end and one at the very start are
    /// separate events at the same instant, and both belong to the span
    /// that reaches the wrap — the end of one pass and the start of the
    /// next, in the order met (backwards: the start, then the end of the
    /// pass below). A span that starts exactly on a wrap therefore reports
    /// neither, unless `include_from` is set, and then only what lies in
    /// the direction of play. A looping span as long as the clip or longer
    /// reports each event once. Ping-pong is followed pass by pass, each in
    /// its own direction, for at most four passes; anything beyond that is
    /// not reported. An event at a ping-pong turn is one crossing.
    pub fn events_over(
        &self,
        from: Fixed,
        to: Fixed,
        loop_mode: LoopMode,
        include_from: bool,
        out: &mut Vec<usize>,
    ) {
        let d = self.duration;
        if loop_mode == LoopMode::Clamp || d <= Fixed::ZERO {
            let clamp = |t: Fixed| t.max(Fixed::ZERO).min(d.max(Fixed::ZERO));
            self.span(clamp(from), clamp(to), include_from, out);
            return;
        }
        let forward = to >= from;
        let ping_pong = loop_mode == LoopMode::PingPong;
        if !ping_pong && (to - from).abs() >= d {
            if forward {
                out.extend(0..self.events.len());
            } else {
                out.extend((0..self.events.len()).rev());
            }
            return;
        }
        let length = i128::from(d.to_bits());
        let narrow = |v: i128| Fixed::from_bits(i64::try_from(v).unwrap_or(i64::MAX));
        let (mut at, end) = (i128::from(from.to_bits()), i128::from(to.to_bits()));
        let mut include = include_from;
        if at == end {
            let pass = at.div_euclid(length);
            let local = at - pass * length;
            let folded = if ping_pong && pass % 2 != 0 {
                length - local
            } else {
                local
            };
            self.span(narrow(folded), narrow(folded), include, out);
            return;
        }
        for _ in 0..4 {
            if at == end {
                break;
            }
            // The pass this stretch lies in; standing exactly on a boundary
            // and heading back means the pass below it.
            let mut pass = at.div_euclid(length);
            if !forward && at == pass * length {
                pass -= 1;
            }
            let (low, high) = (pass * length, (pass + 1) * length);
            let next = if forward { end.min(high) } else { end.max(low) };
            let fold = |u: i128| {
                let local = u - low;
                narrow(if ping_pong && pass % 2 != 0 {
                    length - local
                } else {
                    local
                })
            };
            self.span(fold(at), fold(next), include, out);
            // A loop that reaches a wrap jumps to the other end, and what
            // sits there is met on arrival — by this span, even when it ends
            // here, so the next span (which starts here) must not repeat it.
            // A ping-pong turns round where it is: nothing more to meet.
            if !ping_pong && (next == high || next == low) {
                let other = if forward { Fixed::ZERO } else { d };
                self.span(other, other, true, out);
            }
            include = false;
            at = next;
        }
    }
}

/// Plays one clip without a graph: a door, a prop, a cutscene track.
///
/// Holds the playback time, rate and loop mode (all public — set them
/// freely) and the cursor that makes sampling cheap.
#[derive(Clone, Debug)]
pub struct ClipPlayer {
    /// Playback time in seconds, unwrapped: it keeps counting through
    /// loops.
    pub time: Fixed,
    /// Playback rate; negative plays backwards, zero pauses.
    pub speed: Fixed,
    /// What happens past the clip's ends.
    pub loop_mode: LoopMode,
    cursor: ClipCursor,
    started: bool,
    /// The part of `dt * speed` too small for `time` to hold, kept for the
    /// next advance so that slow motion is not rounded away tick by tick.
    carry: i64,
}

impl ClipPlayer {
    /// A player at time zero and normal speed.
    #[must_use]
    pub fn new(loop_mode: LoopMode) -> Self {
        Self {
            time: Fixed::ZERO,
            speed: Fixed::ONE,
            loop_mode,
            cursor: ClipCursor::default(),
            started: false,
            carry: 0,
        }
    }

    /// Jumps to a playback time. Events in between do not fire; an event
    /// exactly at the new time fires on the next advance.
    pub fn seek(&mut self, time: Fixed) {
        self.time = time;
        self.started = false;
        self.carry = 0;
    }

    /// Moves playback on by `dt` seconds (scaled by the speed) and appends
    /// the indices of the clip events passed to `fired`, in the order they
    /// were passed. A negative `dt` is treated as zero; play backwards with
    /// a negative speed. The exact product of `dt` and the speed is used,
    /// with the fraction that does not fit `time` carried forward, so any
    /// rate advances exactly on average.
    pub fn advance(&mut self, clip: &Clip, dt: Fixed, fired: &mut Vec<usize>) {
        let from = self.time;
        let exact = i128::from(dt.max(Fixed::ZERO).to_bits()) * i128::from(self.speed.to_bits())
            + i128::from(self.carry);
        let whole = exact >> 16;
        self.carry = i64::try_from(exact - (whole << 16)).unwrap_or(0);
        let step = i64::try_from(whole).unwrap_or(if whole < 0 { i64::MIN } else { i64::MAX });
        self.time = Fixed::from_bits(self.time.to_bits().saturating_add(step));
        clip.events_over(from, self.time, self.loop_mode, !self.started, fired);
        self.started = true;
    }

    /// The clip-local time being shown.
    #[must_use]
    pub fn clip_time(&self, clip: &Clip) -> Fixed {
        self.loop_mode.wrap(self.time, clip.duration())
    }

    /// Whether a clamped clip has run to its end (in the direction of
    /// play). Looping modes never finish.
    #[must_use]
    pub fn finished(&self, clip: &Clip) -> bool {
        self.loop_mode == LoopMode::Clamp
            && if self.speed >= Fixed::ZERO {
                self.time >= clip.duration()
            } else {
                self.time <= Fixed::ZERO
            }
    }

    /// Samples the clip at the current time into `pose`, writing only the
    /// components the clip animates.
    pub fn sample(&mut self, clip: &Clip, pose: &mut Pose) {
        clip.sample(self.clip_time(clip), &mut self.cursor, pose);
    }

    /// FNV-1a over the time, speed, loop mode, the carried fraction and
    /// whether playback has begun. The cursor is an accelerator and is
    /// left out.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut h = Fnv::new();
        h.fixed(self.time);
        h.fixed(self.speed);
        h.u32(self.loop_mode as u32);
        h.u32(u32::from(self.started));
        h.bytes(&self.carry.to_le_bytes());
        h.finish()
    }
}

impl Clip {
    /// The value of one track at `time`, and its per-second slope where
    /// the track is a cubic spline (zero otherwise). `width` is the number
    /// of scalars per value; four means a rotation.
    pub(crate) fn track_value(
        &self,
        values: usize,
        time_set: usize,
        width: usize,
        interpolation: Interpolation,
        time: Fixed,
    ) -> ([Fixed; 4], [Fixed; 4]) {
        let seg = locate(self.set_times(time_set), time, usize::MAX);
        let v = &self.values[values..];
        let value = match width {
            1 => [
                sample_scalar(v, interpolation, seg),
                Fixed::ZERO,
                Fixed::ZERO,
                Fixed::ZERO,
            ],
            4 => {
                let q = sample_quat(v, interpolation, seg);
                [q.x, q.y, q.z, q.w]
            }
            _ => {
                let p = sample_vec3(v, interpolation, seg);
                [p.x, p.y, p.z, Fixed::ZERO]
            }
        };
        let mut slope = [Fixed::ZERO; 4];
        if interpolation == Interpolation::CubicSpline && seg.key != seg.next {
            let (k, n) = (seg.key * width * 3, seg.next * width * 3);
            let u = seg.u;
            let u2 = u * u;
            let three = Fixed::from_int(3);
            let ends = (Fixed::from_int(6) * (u2 - u)) / seg.dt;
            let out_weight = three * u2 - Fixed::from_int(4) * u + Fixed::ONE;
            let in_weight = three * u2 - Fixed::TWO * u;
            for (i, s) in slope.iter_mut().enumerate().take(width) {
                let (p0, m0) = (v[k + width + i], v[k + width * 2 + i]);
                let (p1, m1) = (v[n + width + i], v[n + i]);
                *s = ends * (p0 - p1) + out_weight * m0 + in_weight * m1;
            }
        }
        (value, slope)
    }
}
