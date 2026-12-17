//! Curl noise: a divergence-free flow field for turbulence.
//!
//! A vector potential is built from lattice value noise — one hash per
//! lattice corner yields all three components, so the eight corner
//! lookups are shared — interpolated with a quintic fade whose
//! derivative is known in closed form. The curl of that potential is
//! the flow: it has no sources or sinks, so particles carried by it
//! swirl without bunching up or thinning out.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::many_single_char_names,
    clippy::similar_names,
    reason = "lattice arithmetic: the names are the textbook's and the casts wrap by design"
)]

use renew_math::Vec3;

/// Three values in `-1.0..=1.0` for a lattice corner.
#[inline]
fn corner(x: i32, y: i32, z: i32) -> [f32; 3] {
    const SCALE: f32 = 2.0 / 1023.0;
    let mut h = (x as u32).wrapping_mul(0x8DA6_B343)
        ^ (y as u32).wrapping_mul(0xD816_3841)
        ^ (z as u32).wrapping_mul(0xCB1A_B31F);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    h = h.wrapping_mul(0x297A_2D39);
    h ^= h >> 15;
    [
        (h & 1023) as f32 * SCALE - 1.0,
        ((h >> 10) & 1023) as f32 * SCALE - 1.0,
        ((h >> 20) & 1023) as f32 * SCALE - 1.0,
    ]
}

/// The curl of the noise potential at `p`: a flow direction whose
/// magnitude is of order one. Total: a `p` that is not finite gives
/// zero, and lattice coordinates beyond the integer range wrap (the
/// field repeats there rather than overflowing).
#[must_use]
pub fn curl(p: Vec3) -> Vec3 {
    if !p.is_finite() {
        return Vec3::ZERO;
    }
    let fx = p.x.floor();
    let fy = p.y.floor();
    let fz = p.z.floor();
    let (ix, iy, iz) = (fx as i32, fy as i32, fz as i32);
    // Beyond f32's integer precision the fraction is zero; clamped so a
    // rounding fraction cannot leave 0..=1.
    let (x, y, z) = (
        (p.x - fx).clamp(0.0, 1.0),
        (p.y - fy).clamp(0.0, 1.0),
        (p.z - fz).clamp(0.0, 1.0),
    );
    // Quintic fade and its derivative.
    let fade = |t: f32| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    let dfade = |t: f32| 30.0 * t * t * (t * (t - 2.0) + 1.0);
    let (u, v, w) = (fade(x), fade(y), fade(z));
    let (du, dv, dw) = (dfade(x), dfade(y), dfade(z));

    let a = corner(ix, iy, iz);
    let b = corner(ix.wrapping_add(1), iy, iz);
    let c = corner(ix, iy.wrapping_add(1), iz);
    let d = corner(ix.wrapping_add(1), iy.wrapping_add(1), iz);
    let e = corner(ix, iy, iz.wrapping_add(1));
    let f = corner(ix.wrapping_add(1), iy, iz.wrapping_add(1));
    let g = corner(ix, iy.wrapping_add(1), iz.wrapping_add(1));
    let h = corner(ix.wrapping_add(1), iy.wrapping_add(1), iz.wrapping_add(1));

    // Gradient of each potential component: [d/dx, d/dy, d/dz].
    let mut grad = [[0.0f32; 3]; 3];
    for (n, out) in grad.iter_mut().enumerate() {
        let k1 = b[n] - a[n];
        let k2 = c[n] - a[n];
        let k3 = e[n] - a[n];
        let k4 = a[n] - b[n] - c[n] + d[n];
        let k5 = a[n] - c[n] - e[n] + g[n];
        let k6 = a[n] - b[n] - e[n] + f[n];
        let k7 = -a[n] + b[n] + c[n] - d[n] + e[n] - f[n] - g[n] + h[n];
        out[0] = du * (k1 + k4 * v + k6 * w + k7 * v * w);
        out[1] = dv * (k2 + k5 * w + k4 * u + k7 * w * u);
        out[2] = dw * (k3 + k6 * u + k5 * v + k7 * u * v);
    }
    Vec3::new(
        grad[2][1] - grad[1][2],
        grad[0][2] - grad[2][0],
        grad[1][0] - grad[0][1],
    )
}

/// [`curl`] summed over `octaves` layers, each twice the frequency and
/// half the weight of the last.
#[must_use]
pub fn curl_fbm(p: Vec3, octaves: u32) -> Vec3 {
    let mut sum = curl(p);
    let mut scale = 2.0;
    let mut weight = 0.5;
    for octave in 1..octaves.clamp(1, 4) {
        // Offset each layer so their lattices do not line up.
        let shift = octave as f32 * 17.31;
        sum += curl(Vec3::new(
            p.x * scale + shift,
            p.y * scale - shift,
            p.z * scale + shift * 0.5,
        )) * weight;
        scale *= 2.0;
        weight *= 0.5;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The field is a curl, so its divergence vanishes: checked by
    /// central differences well inside a lattice cell.
    #[test]
    fn the_flow_has_no_divergence() {
        let h = 1e-2;
        for index in 0..32 {
            let t = index as f32;
            let p = Vec3::new(t * 0.37 + 0.31, t * 0.21 + 0.43, t * 0.53 + 0.37);
            let dx = curl(Vec3::new(p.x + h, p.y, p.z)).x - curl(Vec3::new(p.x - h, p.y, p.z)).x;
            let dy = curl(Vec3::new(p.x, p.y + h, p.z)).y - curl(Vec3::new(p.x, p.y - h, p.z)).y;
            let dz = curl(Vec3::new(p.x, p.y, p.z + h)).z - curl(Vec3::new(p.x, p.y, p.z - h)).z;
            let divergence = (dx + dy + dz) / (2.0 * h);
            assert!(divergence.abs() < 0.2, "divergence {divergence} at {p:?}");
        }
    }

    #[test]
    fn hostile_coordinates_neither_panic_nor_poison() {
        for p in [
            Vec3::new(f32::NAN, 0.0, 0.0),
            Vec3::new(f32::INFINITY, 1.0, 2.0),
            Vec3::new(1.0e30, -1.0e30, 3.0e38),
            Vec3::splat(2_147_483_520.0),
            Vec3::splat(-2_147_483_648.0),
        ] {
            let flow = curl_fbm(p, 4);
            assert!(flow.is_finite(), "{p:?} gave {flow:?}");
        }
    }

    #[test]
    fn the_flow_is_not_trivially_zero() {
        let total: f32 = (0..64)
            .map(|i| curl(Vec3::new(i as f32 * 0.31, 0.4, i as f32 * 0.17)).length())
            .sum();
        assert!(total > 8.0, "the field barely moves anything: {total}");
    }
}
