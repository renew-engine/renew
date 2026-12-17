//! The binary form of a clip.
//!
//! Little-endian throughout. Each key array is stored at the narrowest
//! integer width that holds it after shifting out the trailing zero bits
//! all its values share, so a quantised clip shrinks without a separate
//! compressed format; time arrays are delta-coded first. The file ends in
//! an FNV-1a checksum of everything before it.
//!
//! Decoding trusts nothing: every count is checked against the bytes that
//! remain before anything is allocated, and every structural rule the
//! sampler relies on is re-established.

use renew_fixed::{Affine3, Fixed, Mat3, Quat, Vec3};

use crate::clip::{Channel, Clip, ClipEvent, Curve, Interpolation, Target, TimeSet, stride};
use crate::error::AnimError;
use crate::math::{Fnv, Trs};
use crate::skeleton::{ROOT, Skeleton, Socket};

const MAGIC: &[u8; 4] = b"RNAC";
const VERSION: u16 = 1;
const FLAG_ADDITIVE: u16 = 1;
const MODE_RAW: u8 = 0;
const MODE_DELTA: u8 = 1;

// The fewest bytes one record of each kind can take. A count read from the
// data is checked against the bytes that remain divided by these before
// anything is reserved for it, so a file cannot ask for more memory than a
// small multiple of its own size.
/// Key count, array header, one byte of data.
const TIME_SET_BYTES: usize = 4 + 3 + 1;
/// Joint, target, interpolation, time set, array header.
const CHANNEL_BYTES: usize = 2 + 1 + 1 + 4 + 3;
/// Name length, interpolation, time set, array header.
const CURVE_BYTES: usize = 2 + 1 + 4 + 3;
/// Time, value, name length.
const EVENT_BYTES: usize = 8 + 8 + 2;
/// Name length, parent; then at least a byte each of rest pose and bind.
const JOINT_BYTES: usize = 2 + 2 + 10 + 12;
/// Name length, joint; then at least a byte per scalar of the offset.
const SOCKET_BYTES: usize = 2 + 4 + 10;

fn put_str(out: &mut Vec<u8>, s: &str) {
    // Cut over-long names at a character boundary so they still decode.
    let mut end = s.len().min(usize::from(u16::MAX));
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    let len = u16::try_from(end).unwrap_or(u16::MAX);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&s.as_bytes()[..end]);
}

fn put_count(out: &mut Vec<u8>, n: usize) {
    out.extend_from_slice(&u32::try_from(n).unwrap_or(u32::MAX).to_le_bytes());
}

fn put_array(out: &mut Vec<u8>, values: &[Fixed], mode: u8) {
    let mut raw: Vec<i64> = values.iter().map(|v| v.to_bits()).collect();
    if mode == MODE_DELTA {
        for i in (1..raw.len()).rev() {
            raw[i] = raw[i].wrapping_sub(raw[i - 1]);
        }
    }
    let all = raw.iter().fold(0i64, |acc, v| acc | *v);
    let shift = if all == 0 {
        0
    } else {
        all.trailing_zeros().min(62)
    };
    let width: u8 = if raw.iter().all(|v| i8::try_from(*v >> shift).is_ok()) {
        1
    } else if raw.iter().all(|v| i16::try_from(*v >> shift).is_ok()) {
        2
    } else if raw.iter().all(|v| i32::try_from(*v >> shift).is_ok()) {
        4
    } else {
        8
    };
    out.push(mode);
    out.push(u8::try_from(shift).unwrap_or(0));
    out.push(width);
    for v in raw {
        let bytes = (v >> shift).to_le_bytes();
        out.extend_from_slice(&bytes[..usize::from(width)]);
    }
}

/// Whether two of the names are equal. Sorts, so a file with many names
/// costs `n log n` comparisons, not one per pair.
fn has_duplicates<'a>(names: impl Iterator<Item = &'a str>) -> bool {
    let mut sorted: Vec<&str> = names.collect();
    sorted.sort_unstable();
    sorted.windows(2).any(|w| w[0] == w[1])
}

const fn tag(interpolation: Interpolation) -> u8 {
    match interpolation {
        Interpolation::Step => 0,
        Interpolation::Linear => 1,
        Interpolation::CubicSpline => 2,
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], AnimError> {
        if self.bytes.len() < n {
            return Err(AnimError::Malformed("unexpected end of data"));
        }
        let (head, tail) = self.bytes.split_at(n);
        self.bytes = tail;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8, AnimError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, AnimError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn count(&mut self) -> Result<usize, AnimError> {
        let b = self.take(4)?;
        // A count wider than the address space is bounded by the data checks
        // that follow every count.
        Ok(usize::try_from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])).unwrap_or(usize::MAX))
    }

    fn i64(&mut self) -> Result<i64, AnimError> {
        let b = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(i64::from_le_bytes(a))
    }

    fn str(&mut self) -> Result<String, AnimError> {
        let len = usize::from(self.u16()?);
        let bytes = self.take(len)?;
        core::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| AnimError::Malformed("name is not UTF-8"))
    }

    fn interpolation(&mut self) -> Result<Interpolation, AnimError> {
        match self.u8()? {
            0 => Ok(Interpolation::Step),
            1 => Ok(Interpolation::Linear),
            2 => Ok(Interpolation::CubicSpline),
            _ => Err(AnimError::Malformed("unknown interpolation")),
        }
    }

    /// Reads `count` packed values and appends them to `out`.
    fn array(
        &mut self,
        count: usize,
        expect_mode: u8,
        out: &mut Vec<Fixed>,
    ) -> Result<(), AnimError> {
        let mode = self.u8()?;
        let shift = u32::from(self.u8()?);
        let width = usize::from(self.u8()?);
        if mode != expect_mode {
            return Err(AnimError::Malformed("unexpected array coding"));
        }
        if shift > 62 || !matches!(width, 1 | 2 | 4 | 8) {
            return Err(AnimError::Malformed("bad array header"));
        }
        let total = count
            .checked_mul(width)
            .ok_or(AnimError::Malformed("array too large"))?;
        let data = self.take(total)?;
        let overflow = AnimError::Malformed("array value overflows");
        let mut previous = 0i64;
        for (i, chunk) in data.chunks_exact(width).enumerate() {
            let negative = chunk[width - 1] & 0x80 != 0;
            let mut wide = [if negative { 0xff } else { 0u8 }; 8];
            wide[..width].copy_from_slice(chunk);
            let mut value = i64::from_le_bytes(wide)
                .checked_mul(1i64 << shift)
                .ok_or(overflow.clone())?;
            if mode == MODE_DELTA && i > 0 {
                value = previous.checked_add(value).ok_or(overflow.clone())?;
            }
            previous = value;
            out.push(Fixed::from_bits(value));
        }
        Ok(())
    }
}

impl Clip {
    /// Encodes the clip to its compact binary form. Names longer than
    /// 65 535 bytes are truncated.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.values.len() * 3);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        let flags = if self.additive { FLAG_ADDITIVE } else { 0 };
        out.extend_from_slice(&flags.to_le_bytes());
        put_str(&mut out, &self.name);
        put_count(&mut out, self.joint_count);
        out.extend_from_slice(&self.duration.to_bits().to_le_bytes());
        put_count(&mut out, self.time_sets.len());
        for set in &self.time_sets {
            put_count(&mut out, set.len);
            put_array(
                &mut out,
                &self.times[set.start..set.start + set.len],
                MODE_DELTA,
            );
        }
        put_count(&mut out, self.channels.len());
        for c in &self.channels {
            out.extend_from_slice(&c.joint.to_le_bytes());
            out.push(match c.target {
                Target::Translation => 0,
                Target::Rotation => 1,
                Target::Scale => 2,
            });
            out.push(tag(c.interpolation));
            put_count(&mut out, c.time_set);
            let len = self.time_sets[c.time_set].len * stride(c.target.width(), c.interpolation);
            put_array(&mut out, &self.values[c.values..c.values + len], MODE_RAW);
        }
        put_count(&mut out, self.curves.len());
        for c in &self.curves {
            put_str(&mut out, &c.name);
            out.push(tag(c.interpolation));
            put_count(&mut out, c.time_set);
            let len = self.time_sets[c.time_set].len * stride(1, c.interpolation);
            put_array(&mut out, &self.values[c.values..c.values + len], MODE_RAW);
        }
        put_count(&mut out, self.events.len());
        for e in &self.events {
            out.extend_from_slice(&e.time.to_bits().to_le_bytes());
            out.extend_from_slice(&e.value.to_bits().to_le_bytes());
            put_str(&mut out, &e.name);
        }
        let mut h = Fnv::new();
        h.bytes(&out);
        out.extend_from_slice(&h.finish().to_le_bytes());
        out
    }

    /// Decodes a clip, validating everything.
    ///
    /// # Errors
    ///
    /// [`AnimError::Malformed`] naming the first rule the bytes break:
    /// wrong magic or version, a failed checksum, truncation, counts that
    /// exceed the data, key times out of order, channels out of range or
    /// order, duplicate curve names, unsorted events, or trailing bytes.
    #[expect(
        clippy::too_many_lines,
        reason = "one linear pass over the format, each field validated where it is read"
    )]
    pub fn decode(bytes: &[u8]) -> Result<Clip, AnimError> {
        let Some(body_len) = bytes.len().checked_sub(8) else {
            return Err(AnimError::Malformed("unexpected end of data"));
        };
        let (body, sum) = bytes.split_at(body_len);
        let mut h = Fnv::new();
        h.bytes(body);
        if h.finish().to_le_bytes() != sum {
            return Err(AnimError::Malformed("checksum mismatch"));
        }
        let mut r = Reader { bytes: body };
        if r.take(4)? != MAGIC {
            return Err(AnimError::Malformed("not a clip"));
        }
        if r.u16()? != VERSION {
            return Err(AnimError::Malformed("unsupported version"));
        }
        let flags = r.u16()?;
        if flags & !FLAG_ADDITIVE != 0 {
            return Err(AnimError::Malformed("unknown flags"));
        }
        let name = r.str()?;
        let joint_count = r.count()?;
        if joint_count >= usize::from(u16::MAX) {
            return Err(AnimError::Malformed("too many joints"));
        }
        let duration = Fixed::from_bits(r.i64()?);
        if duration < Fixed::ZERO {
            return Err(AnimError::Malformed("negative duration"));
        }

        let mut times = Vec::new();
        let set_count = r.count()?;
        if set_count > r.bytes.len() / TIME_SET_BYTES {
            return Err(AnimError::Malformed("time set count exceeds data"));
        }
        let mut time_sets = Vec::with_capacity(set_count);
        for _ in 0..set_count {
            let len = r.count()?;
            if len == 0 {
                return Err(AnimError::Malformed("empty time set"));
            }
            let start = times.len();
            r.array(len, MODE_DELTA, &mut times)?;
            let set = &times[start..];
            if set[0] < Fixed::ZERO || set.windows(2).any(|w| w[1] <= w[0]) {
                return Err(AnimError::Malformed("key times out of order"));
            }
            time_sets.push(TimeSet { start, len });
        }

        let mut values = Vec::new();
        let channel_count = r.count()?;
        if channel_count > r.bytes.len() / CHANNEL_BYTES {
            return Err(AnimError::Malformed("channel count exceeds data"));
        }
        let mut channels: Vec<Channel> = Vec::with_capacity(channel_count);
        for _ in 0..channel_count {
            let joint = r.u16()?;
            if usize::from(joint) >= joint_count {
                return Err(AnimError::Malformed("channel joint out of range"));
            }
            let target = match r.u8()? {
                0 => Target::Translation,
                1 => Target::Rotation,
                2 => Target::Scale,
                _ => return Err(AnimError::Malformed("unknown channel target")),
            };
            let interpolation = r.interpolation()?;
            let time_set = r.count()?;
            let set = time_sets
                .get(time_set)
                .ok_or(AnimError::Malformed("channel time set out of range"))?;
            if channels
                .last()
                .is_some_and(|p| (p.joint, p.target) >= (joint, target))
            {
                return Err(AnimError::Malformed("channels out of order"));
            }
            let len = set
                .len
                .checked_mul(stride(target.width(), interpolation))
                .ok_or(AnimError::Malformed("array too large"))?;
            let offset = values.len();
            r.array(len, MODE_RAW, &mut values)?;
            channels.push(Channel {
                joint,
                target,
                interpolation,
                time_set,
                values: offset,
            });
        }

        let curve_count = r.count()?;
        if curve_count > r.bytes.len() / CURVE_BYTES {
            return Err(AnimError::Malformed("curve count exceeds data"));
        }
        let mut curves: Vec<Curve> = Vec::with_capacity(curve_count);
        for _ in 0..curve_count {
            let name = r.str()?;
            let interpolation = r.interpolation()?;
            let time_set = r.count()?;
            let set = time_sets
                .get(time_set)
                .ok_or(AnimError::Malformed("curve time set out of range"))?;
            let len = set
                .len
                .checked_mul(stride(1, interpolation))
                .ok_or(AnimError::Malformed("array too large"))?;
            let offset = values.len();
            r.array(len, MODE_RAW, &mut values)?;
            curves.push(Curve {
                name,
                interpolation,
                time_set,
                values: offset,
            });
        }
        // Sorted, so that the check costs n log n however many names a
        // file holds.
        if has_duplicates(curves.iter().map(|c| c.name.as_str())) {
            return Err(AnimError::Malformed("duplicate curve name"));
        }

        let event_count = r.count()?;
        if event_count > r.bytes.len() / EVENT_BYTES {
            return Err(AnimError::Malformed("event count exceeds data"));
        }
        let mut events: Vec<ClipEvent> = Vec::with_capacity(event_count);
        for _ in 0..event_count {
            let time = Fixed::from_bits(r.i64()?);
            let value = Fixed::from_bits(r.i64()?);
            let name = r.str()?;
            if time < Fixed::ZERO || events.last().is_some_and(|p| p.time > time) {
                return Err(AnimError::Malformed("events out of order"));
            }
            events.push(ClipEvent { time, name, value });
        }
        if !r.bytes.is_empty() {
            return Err(AnimError::Malformed("trailing bytes"));
        }
        Ok(Clip {
            name,
            joint_count,
            duration,
            additive: flags & FLAG_ADDITIVE != 0,
            times,
            time_sets,
            values,
            channels,
            curves,
            events,
        })
    }
}

const SKELETON_MAGIC: &[u8; 4] = b"RNSK";

fn trs_scalars(t: &Trs) -> [Fixed; 10] {
    [
        t.translation.x,
        t.translation.y,
        t.translation.z,
        t.rotation.x,
        t.rotation.y,
        t.rotation.z,
        t.rotation.w,
        t.scale.x,
        t.scale.y,
        t.scale.z,
    ]
}

fn trs_from(v: &[Fixed; 10]) -> Result<Trs, AnimError> {
    let rotation = Quat::new(v[3], v[4], v[5], v[6]);
    let off_unit = (rotation.length_squared() - Fixed::ONE).abs();
    if off_unit > Fixed::from_ratio(1, 16) {
        return Err(AnimError::Malformed("rotation is not unit length"));
    }
    Ok(Trs::new(
        Vec3::new(v[0], v[1], v[2]),
        rotation,
        Vec3::new(v[7], v[8], v[9]),
    ))
}

impl Skeleton {
    /// Encodes the skeleton — hierarchy, names, rest pose, inverse binds
    /// and sockets — in the same style as [`Clip::encode`]. Names longer
    /// than 65 535 bytes are truncated.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let count = self.joint_count();
        let mut out = Vec::with_capacity(32 + count * 96);
        out.extend_from_slice(SKELETON_MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        put_count(&mut out, count);
        let mut rest = Vec::with_capacity(count * 10);
        let mut bind = Vec::with_capacity(count * 12);
        for (joint, parent) in self.parents_raw().iter().enumerate() {
            put_str(&mut out, self.name(joint));
            out.extend_from_slice(&parent.to_le_bytes());
            rest.extend_from_slice(&trs_scalars(self.rest(joint)));
            let m = self.inverse_bind(joint);
            for v in m.linear.cols.iter().chain([&m.translation]) {
                bind.extend_from_slice(&[v.x, v.y, v.z]);
            }
        }
        put_array(&mut out, &rest, MODE_RAW);
        put_array(&mut out, &bind, MODE_RAW);
        put_count(&mut out, self.socket_count());
        let mut offsets = Vec::with_capacity(self.socket_count() * 10);
        for socket in self.sockets() {
            put_str(&mut out, &socket.name);
            put_count(&mut out, socket.joint);
            offsets.extend_from_slice(&trs_scalars(&socket.offset));
        }
        put_array(&mut out, &offsets, MODE_RAW);
        let mut h = Fnv::new();
        h.bytes(&out);
        out.extend_from_slice(&h.finish().to_le_bytes());
        out
    }

    /// Decodes a skeleton, validating everything.
    ///
    /// # Errors
    ///
    /// [`AnimError::Malformed`] naming the first rule the bytes break:
    /// wrong magic or version, a failed checksum, truncation, a parent
    /// that does not come before its child, a duplicate name, a rotation
    /// that is not unit length, a socket on a missing joint, or trailing
    /// bytes.
    pub fn decode(bytes: &[u8]) -> Result<Skeleton, AnimError> {
        let Some(body_len) = bytes.len().checked_sub(8) else {
            return Err(AnimError::Malformed("unexpected end of data"));
        };
        let (body, sum) = bytes.split_at(body_len);
        let mut h = Fnv::new();
        h.bytes(body);
        if h.finish().to_le_bytes() != sum {
            return Err(AnimError::Malformed("checksum mismatch"));
        }
        let mut r = Reader { bytes: body };
        if r.take(4)? != SKELETON_MAGIC {
            return Err(AnimError::Malformed("not a skeleton"));
        }
        if r.u16()? != VERSION {
            return Err(AnimError::Malformed("unsupported version"));
        }
        if r.u16()? != 0 {
            return Err(AnimError::Malformed("unknown flags"));
        }
        let count = r.count()?;
        if count >= usize::from(ROOT) || count > r.bytes.len() / JOINT_BYTES {
            return Err(AnimError::Malformed("joint count exceeds data"));
        }
        let mut names: Vec<String> = Vec::with_capacity(count);
        let mut parents = Vec::with_capacity(count);
        for joint in 0..count {
            let name = r.str()?;
            let parent = r.u16()?;
            if parent != ROOT && usize::from(parent) >= joint {
                return Err(AnimError::Malformed("parent does not precede child"));
            }
            names.push(name);
            parents.push(parent);
        }
        if has_duplicates(names.iter().map(String::as_str)) {
            return Err(AnimError::Malformed("duplicate joint name"));
        }
        let mut scalars = Vec::new();
        r.array(count.saturating_mul(10), MODE_RAW, &mut scalars)?;
        let rest = scalars
            .as_chunks::<10>()
            .0
            .iter()
            .map(trs_from)
            .collect::<Result<Vec<Trs>, AnimError>>()?;
        scalars.clear();
        r.array(count.saturating_mul(12), MODE_RAW, &mut scalars)?;
        let inverse_bind = scalars
            .as_chunks::<12>()
            .0
            .iter()
            .map(|v| Affine3 {
                linear: Mat3::from_cols(
                    Vec3::new(v[0], v[1], v[2]),
                    Vec3::new(v[3], v[4], v[5]),
                    Vec3::new(v[6], v[7], v[8]),
                ),
                translation: Vec3::new(v[9], v[10], v[11]),
            })
            .collect();
        let socket_count = r.count()?;
        if socket_count > r.bytes.len() / SOCKET_BYTES {
            return Err(AnimError::Malformed("socket count exceeds data"));
        }
        let mut heads: Vec<(String, usize)> = Vec::with_capacity(socket_count);
        for _ in 0..socket_count {
            let name = r.str()?;
            let joint = r.count()?;
            if joint >= count {
                return Err(AnimError::Malformed("socket joint out of range"));
            }
            heads.push((name, joint));
        }
        if has_duplicates(heads.iter().map(|(n, _)| n.as_str())) {
            return Err(AnimError::Malformed("duplicate socket name"));
        }
        scalars.clear();
        r.array(socket_count.saturating_mul(10), MODE_RAW, &mut scalars)?;
        let mut sockets = Vec::with_capacity(socket_count);
        for ((name, joint), v) in heads.into_iter().zip(scalars.as_chunks::<10>().0) {
            sockets.push(Socket {
                name,
                joint,
                offset: trs_from(v)?,
            });
        }
        if !r.bytes.is_empty() {
            return Err(AnimError::Malformed("trailing bytes"));
        }
        Ok(Skeleton::from_parts(
            names,
            parents,
            rest,
            inverse_bind,
            sockets,
        ))
    }
}
