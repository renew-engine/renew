//! Per-particle trail history: a fixed ring of past positions for each
//! pool slot, kept in step with the pool's own swap-removes.

#![allow(
    clippy::cast_possible_truncation,
    reason = "ring indices are bounded by the ring length, which is at most 1024"
)]

use renew_math::Vec3;

/// Rings of `(position, time laid)` per particle. All storage is
/// allocated once for the pool's capacity.
///
/// After the particles' own rings sit a fixed number of orphan rings:
/// where a trail is to outlive its particle, the dying particle's ring
/// is copied into the next orphan slot (the oldest orphan is
/// overwritten) and fades out there.
#[derive(Debug)]
pub(crate) struct TrailStore {
    ring: usize,
    positions: Vec<Vec3>,
    stamps: Vec<f32>,
    /// Ring index of each particle's newest point.
    head: Vec<u16>,
    /// Points each particle currently holds.
    len: Vec<u16>,
    /// Ring number of the first orphan slot.
    orphan_base: usize,
    orphan_head: Vec<u16>,
    orphan_len: Vec<u16>,
    /// Colour and full width each orphan was left with.
    orphan_look: Vec<([f32; 4], f32)>,
    orphan_next: usize,
}

impl TrailStore {
    pub fn new(capacity: usize, ring: usize, orphans: usize) -> Self {
        Self {
            ring,
            positions: vec![Vec3::ZERO; (capacity + orphans) * ring],
            stamps: vec![0.0; (capacity + orphans) * ring],
            head: Vec::with_capacity(capacity),
            len: Vec::with_capacity(capacity),
            orphan_base: capacity,
            orphan_head: vec![0; orphans],
            orphan_len: vec![0; orphans],
            orphan_look: vec![([1.0; 4], 0.0); orphans],
            orphan_next: 0,
        }
    }

    /// A new particle joins the end of the pool with an empty trail.
    pub fn push_particle(&mut self) {
        self.head.push(0);
        self.len.push(0);
    }

    /// Mirror the pool's `swap_remove(index)`.
    pub fn swap_remove(&mut self, index: usize) {
        let last = self.head.len() - 1;
        if index != last {
            let (from, to) = (last * self.ring, index * self.ring);
            self.positions.copy_within(from..from + self.ring, to);
            self.stamps.copy_within(from..from + self.ring, to);
        }
        self.head.swap_remove(index);
        self.len.swap_remove(index);
    }

    pub fn clear(&mut self) {
        self.head.clear();
        self.len.clear();
        self.orphan_len.fill(0);
    }

    /// Lay a point for particle `index` if it has moved far enough, and
    /// drop points older than `lifetime`.
    pub fn update(
        &mut self,
        index: usize,
        position: Vec3,
        now: f32,
        min_distance: f32,
        lifetime: f32,
    ) {
        let base = index * self.ring;
        let head = self.head[index] as usize;
        let mut len = self.len[index] as usize;
        let lay = len == 0 || {
            let newest = self.positions[base + head];
            (position - newest).length_squared() >= min_distance * min_distance
        };
        if lay {
            let slot = if len == 0 {
                head
            } else {
                (head + 1) % self.ring
            };
            self.positions[base + slot] = position;
            self.stamps[base + slot] = now;
            self.head[index] = slot as u16;
            len = (len + 1).min(self.ring);
        }
        let head = self.head[index] as usize;
        self.len[index] = self.unexpired(base, head, len, now, lifetime) as u16;
    }

    /// How many of a ring's `len` points to keep: those younger than
    /// `lifetime`, and the newest expired one while the point after it
    /// lives (the tail is cut part-way along that segment). Oldest
    /// first: ages are monotonic along the ring.
    fn unexpired(
        &self,
        base: usize,
        head: usize,
        mut len: usize,
        now: f32,
        lifetime: f32,
    ) -> usize {
        while len > 0 {
            let oldest = (head + self.ring - (len - 1)) % self.ring;
            if now - self.stamps[base + oldest] <= lifetime {
                break;
            }
            if len >= 2 {
                let newer = (head + self.ring - (len - 2)) % self.ring;
                if now - self.stamps[base + newer] <= lifetime {
                    break;
                }
            }
            len -= 1;
        }
        len
    }

    /// How many points one ring holds at most.
    pub fn ring(&self) -> usize {
        self.ring
    }

    /// How many points particle `index` holds.
    pub fn len(&self, index: usize) -> usize {
        self.len[index] as usize
    }

    /// Particle `index`'s `k`-th newest point and when it was laid.
    pub fn point(&self, index: usize, k: usize) -> (Vec3, f32) {
        let slot = (self.head[index] as usize + self.ring - k) % self.ring;
        let at = index * self.ring + slot;
        (self.positions[at], self.stamps[at])
    }

    /// Keep particle `index`'s trail after the particle itself is gone,
    /// with the colour and width it had. Without orphan slots this does
    /// nothing.
    pub fn orphan(&mut self, index: usize, color: [f32; 4], width: f32) {
        if self.orphan_head.is_empty() || self.len[index] < 2 {
            return;
        }
        let slot = self.orphan_next;
        self.orphan_next = (slot + 1) % self.orphan_head.len();
        let (from, to) = (index * self.ring, (self.orphan_base + slot) * self.ring);
        self.positions.copy_within(from..from + self.ring, to);
        self.stamps.copy_within(from..from + self.ring, to);
        self.orphan_head[slot] = self.head[index];
        self.orphan_len[slot] = self.len[index];
        self.orphan_look[slot] = (color, width);
    }

    /// Drop orphan points older than `lifetime`.
    pub fn age_orphans(&mut self, now: f32, lifetime: f32) {
        for slot in 0..self.orphan_head.len() {
            let len = self.orphan_len[slot] as usize;
            if len == 0 {
                continue;
            }
            let base = (self.orphan_base + slot) * self.ring;
            let head = self.orphan_head[slot] as usize;
            self.orphan_len[slot] = self.unexpired(base, head, len, now, lifetime) as u16;
        }
    }

    /// How many orphan slots there are (live or not).
    pub fn orphan_slots(&self) -> usize {
        self.orphan_head.len()
    }

    /// Whether any trail left behind still has something to draw.
    pub fn has_orphans(&self) -> bool {
        self.orphan_len.iter().any(|&len| len >= 2)
    }

    /// Forget particle `index`'s trail: the next point it lays starts a
    /// new one (after a jump, such as a wrap).
    pub fn reset(&mut self, index: usize) {
        if let Some(len) = self.len.get_mut(index) {
            *len = 0;
        }
    }

    /// Grow `min`/`max` around every point still held, live or left
    /// behind, and `pad` to the widest trail left behind. Points that
    /// are not finite are skipped.
    pub fn extend_bounds(&self, min: &mut Vec3, max: &mut Vec3, pad: &mut f32) {
        let ring = self.ring;
        let mut take = |base: usize, head: usize, len: usize| {
            for k in 0..len {
                let p = self.positions[base + (head + ring - k) % ring];
                if p.is_finite() {
                    *min = min.min(p);
                    *max = max.max(p);
                }
            }
        };
        for index in 0..self.head.len() {
            take(
                index * ring,
                self.head[index] as usize,
                self.len[index] as usize,
            );
        }
        for slot in 0..self.orphan_head.len() {
            let len = self.orphan_len[slot] as usize;
            if len >= 2 {
                take(
                    (self.orphan_base + slot) * ring,
                    self.orphan_head[slot] as usize,
                    len,
                );
                let width = self.orphan_look[slot].1;
                if width.is_finite() {
                    *pad = pad.max(width);
                }
            }
        }
    }

    /// Points orphan `slot` still holds, and the colour and width it
    /// was left with.
    pub fn orphan_info(&self, slot: usize) -> (usize, [f32; 4], f32) {
        let (color, width) = self.orphan_look[slot];
        (self.orphan_len[slot] as usize, color, width)
    }

    /// Orphan `slot`'s `k`-th newest point and when it was laid.
    pub fn orphan_point(&self, slot: usize, k: usize) -> (Vec3, f32) {
        let at = (self.orphan_base + slot) * self.ring
            + (self.orphan_head[slot] as usize + self.ring - k) % self.ring;
        (self.positions[at], self.stamps[at])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(clippy::cast_precision_loss, reason = "step counts below sixteen")]
    fn a_trail_lays_points_by_distance_expires_them_by_age_and_follows_swaps() {
        let mut store = TrailStore::new(4, 4, 2);
        store.push_particle();
        store.push_particle();
        for step in 0..10 {
            let x = step as f32;
            store.update(0, Vec3::new(x, 0.0, 0.0), x * 0.1, 0.5, 100.0);
            store.update(1, Vec3::new(x * 0.1, 5.0, 0.0), x * 0.1, 0.5, 100.0);
        }
        assert_eq!(store.len(0), 4, "the ring holds its capacity and no more");
        assert_eq!(
            store.point(0, 0).0,
            Vec3::new(9.0, 0.0, 0.0),
            "newest first"
        );
        assert_eq!(store.point(0, 3).0, Vec3::new(6.0, 0.0, 0.0), "oldest last");
        assert_eq!(store.len(1), 2, "a slow particle lays fewer points");
        // The dying particle's trail lives on as an orphan.
        store.orphan(0, [1.0, 0.5, 0.25, 1.0], 0.2);
        assert_eq!(store.orphan_info(0), (4, [1.0, 0.5, 0.25, 1.0], 0.2));
        assert_eq!(store.orphan_point(0, 0).0, Vec3::new(9.0, 0.0, 0.0));
        store.swap_remove(0);
        assert_eq!(
            store.orphan_point(0, 3).0,
            Vec3::new(6.0, 0.0, 0.0),
            "untouched by the swap"
        );
        assert_eq!(
            store.point(0, 0).0.y,
            5.0,
            "the last particle's ring moved into the hole"
        );
        // Far in the future every point has expired.
        store.update(0, Vec3::new(0.9, 5.0, 0.0), 1000.0, 10.0, 1.0);
        assert_eq!(store.len(0), 0);
        store.age_orphans(1000.0, 1.0);
        assert_eq!(store.orphan_info(0).0, 0, "orphans expire too");
    }

    #[test]
    fn bounds_skip_points_that_are_not_finite_and_widths_that_are_not_either() {
        let mut store = TrailStore::new(2, 4, 1);
        store.push_particle();
        store.update(0, Vec3::new(1.0, 0.0, 0.0), 0.0, 0.5, 100.0);
        store.update(0, Vec3::new(f32::NAN, 0.0, 0.0), 0.1, 0.5, 100.0);
        store.update(0, Vec3::new(3.0, 2.0, 0.0), 0.2, 0.5, 100.0);
        let (mut min, mut max, mut pad) = (Vec3::splat(1.0e9), Vec3::splat(-1.0e9), 0.0f32);
        store.extend_bounds(&mut min, &mut max, &mut pad);
        assert_eq!((min.x, max.x, max.y), (1.0, 3.0, 2.0));
        assert_eq!(pad, 0.0);
        // A trail left behind with a width that is not a number leaves the padding alone.
        store.orphan(0, [1.0; 4], f32::NAN);
        store.swap_remove(0);
        store.extend_bounds(&mut min, &mut max, &mut pad);
        assert_eq!(pad, 0.0);
        assert!(store.has_orphans());
    }

    #[test]
    fn a_trail_too_short_to_draw_is_not_left_behind() {
        let mut store = TrailStore::new(2, 4, 1);
        store.push_particle();
        store.update(0, Vec3::ZERO, 0.0, 0.5, 100.0);
        store.orphan(0, [1.0; 4], 0.2);
        assert!(!store.has_orphans(), "one point is not a trail");
        let mut without = TrailStore::new(2, 4, 0);
        without.push_particle();
        for step in 0..3u8 {
            without.update(0, Vec3::new(f32::from(step), 0.0, 0.0), 0.0, 0.5, 100.0);
        }
        without.orphan(0, [1.0; 4], 0.2);
        assert!(!without.has_orphans(), "no orphan slots to hold it");
        assert_eq!(without.orphan_slots(), 0);
        without.reset(0);
        assert_eq!(without.len(0), 0);
        without.reset(9);
    }
}
