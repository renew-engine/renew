//! Collision shapes: what a collider is shaped like, its bounds and its mass.

use crate::hull::ConvexHull;
use crate::math::{Hi, HiMat3, bits, mat_el, sat, shr_round};
use crate::mesh::{HeightField, TriMesh};
use crate::{Aabb, PI};
use renew_fixed::{Fixed, Transform3, Vec3};
use std::sync::Arc;

/// Half-width given to the box around an infinite plane, in metres.
pub(crate) const HUGE: Fixed = Fixed::from_int(1 << 22);

/// The geometry of a collider, in the collider's local frame.
///
/// Capsules and cylinders run along local **Y**. Shared geometry (hulls,
/// meshes, height fields) is reference-counted and immutable, so cloning a
/// shape or a whole world never copies vertex data.
#[derive(Clone, Debug)]
pub enum Shape {
    /// A ball about the local origin.
    Sphere {
        /// Radius in metres.
        radius: Fixed,
    },
    /// A segment along local Y swept by a ball.
    Capsule {
        /// Half the length of the inner segment (so total height is `2 * (half_height + radius)`).
        half_height: Fixed,
        /// Radius in metres.
        radius: Fixed,
    },
    /// A box centred on the local origin.
    Box {
        /// Half the size along each local axis.
        half_extents: Vec3,
    },
    /// A cylinder along local Y, centred on the local origin.
    Cylinder {
        /// Half the length along Y.
        half_height: Fixed,
        /// Radius in metres.
        radius: Fixed,
    },
    /// A convex polyhedron.
    Convex(Arc<ConvexHull>),
    /// A triangle mesh; only for static and kinematic bodies.
    Mesh(Arc<TriMesh>),
    /// A height field; only for static and kinematic bodies.
    HeightField(Arc<HeightField>),
    /// The half-space below the local XZ plane (surface normal local +Y).
    Plane,
}

/// Volume, centroid and inertia-per-unit-mass of a shape in its local frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MassInfo {
    /// Volume in cubic metres.
    pub volume: Hi,
    /// Centroid.
    pub center: Vec3,
    /// Inertia tensor about the centroid divided by mass, in square metres.
    pub unit_inertia: HiMat3,
}

fn sq(a: Fixed) -> i128 {
    bits(a) * bits(a)
}

impl Shape {
    /// The largest radius, half height or half extent a sphere, capsule, cylinder or box
    /// may have, and the furthest a hull vertex may be from its origin: 16,384 metres.
    ///
    /// Up to this size every intermediate of the collision arithmetic fits its integer
    /// type; larger shapes are refused rather than risking overflow.
    pub const MAX_EXTENT: Fixed = Fixed::from_int(1 << 14);

    /// The furthest a mesh or height-field vertex may be from the shape's origin along
    /// any axis: 1,048,576 metres.
    pub const MAX_MESH_EXTENT: Fixed = Fixed::from_int(1 << 20);

    /// Whether the dimensions describe a usable shape: sizes positive and no larger than
    /// [`Shape::MAX_EXTENT`] (meshes and height fields: bounds within
    /// [`Shape::MAX_MESH_EXTENT`]). `World::create_collider` refuses anything else with
    /// `InvalidShape`, and the scene queries treat an invalid query shape as touching nothing.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        let size = |v: Fixed| v > Fixed::ZERO && v <= Self::MAX_EXTENT;
        let within = |b: &Aabb| {
            let m = Self::MAX_MESH_EXTENT;
            let ok = |v: Fixed| v >= -m && v <= m;
            ok(b.min.x) && ok(b.min.y) && ok(b.min.z) && ok(b.max.x) && ok(b.max.y) && ok(b.max.z)
        };
        match self {
            Self::Sphere { radius } => size(*radius),
            // A capsule of zero half height is a sphere; a cylinder of zero half height has
            // no volume and is refused like a zero-size box.
            Self::Capsule {
                half_height,
                radius,
            } => size(*radius) && *half_height >= Fixed::ZERO && *half_height <= Self::MAX_EXTENT,
            Self::Cylinder {
                half_height,
                radius,
            } => size(*radius) && size(*half_height),
            Self::Box { half_extents } => {
                size(half_extents.x) && size(half_extents.y) && size(half_extents.z)
            }
            Self::Convex(h) => h.vertices().len() >= 4 && h.bounding_radius <= Self::MAX_EXTENT,
            Self::Mesh(m) => m.triangle_count() > 0 && within(&m.aabb),
            Self::HeightField(h) => within(&h.aabb),
            Self::Plane => true,
        }
    }

    /// Whether the shape is convex and bounded (the kinds a dynamic body may carry).
    #[must_use]
    pub fn is_convex(&self) -> bool {
        !matches!(self, Self::Mesh(_) | Self::HeightField(_) | Self::Plane)
    }

    /// The radius of the smallest sphere about the local origin that holds the shape.
    #[must_use]
    pub fn bounding_radius(&self) -> Fixed {
        match self {
            Self::Sphere { radius } => *radius,
            Self::Capsule {
                half_height,
                radius,
            } => *half_height + *radius,
            Self::Box { half_extents } => crate::math::length(*half_extents),
            Self::Cylinder {
                half_height,
                radius,
            } => crate::math::length(Vec3::new(*radius, *half_height, Fixed::ZERO)),
            Self::Convex(h) => h.bounding_radius,
            Self::Mesh(m) => crate::math::length(m.aabb.min.abs().component_max(m.aabb.max.abs())),
            Self::HeightField(h) => {
                crate::math::length(h.aabb.min.abs().component_max(h.aabb.max.abs()))
            }
            Self::Plane => HUGE,
        }
    }

    /// The largest ball centred on the shape's centroid that fits inside it; zero for unbounded shapes.
    #[must_use]
    pub fn inner_radius(&self) -> Fixed {
        match self {
            Self::Sphere { radius } | Self::Capsule { radius, .. } => *radius,
            Self::Box { half_extents } => half_extents.x.min(half_extents.y).min(half_extents.z),
            Self::Cylinder {
                half_height,
                radius,
            } => (*half_height).min(*radius),
            Self::Convex(h) => h.inner_radius,
            Self::Mesh(_) | Self::HeightField(_) | Self::Plane => Fixed::ZERO,
        }
    }

    /// The box around the shape in its own frame.
    #[must_use]
    pub fn local_aabb(&self) -> Aabb {
        let sym = |e: Vec3| Aabb { min: -e, max: e };
        match self {
            Self::Sphere { radius } => sym(Vec3::splat(*radius)),
            Self::Capsule {
                half_height,
                radius,
            } => sym(Vec3::new(*radius, *half_height + *radius, *radius)),
            Self::Box { half_extents } => sym(*half_extents),
            Self::Cylinder {
                half_height,
                radius,
            } => sym(Vec3::new(*radius, *half_height, *radius)),
            Self::Convex(h) => h.aabb,
            Self::Mesh(m) => m.aabb,
            Self::HeightField(h) => h.aabb,
            Self::Plane => Aabb {
                min: Vec3::new(-HUGE, -HUGE, -HUGE),
                max: Vec3::new(HUGE, Fixed::ZERO, HUGE),
            },
        }
    }

    /// The world-space box around the shape placed at `pose`.
    #[must_use]
    pub fn aabb(&self, pose: &Transform3) -> Aabb {
        match self {
            Self::Sphere { radius } => {
                let r = Vec3::splat(*radius);
                Aabb {
                    min: pose.translation - r,
                    max: pose.translation + r,
                }
            }
            Self::Capsule {
                half_height,
                radius,
            } => {
                let a = pose
                    .rotation
                    .rotate(Vec3::new(Fixed::ZERO, *half_height, Fixed::ZERO))
                    .abs();
                let e = a + Vec3::splat(*radius);
                Aabb {
                    min: pose.translation - e,
                    max: pose.translation + e,
                }
            }
            Self::Plane => {
                let h = Vec3::splat(HUGE);
                Aabb {
                    min: pose.translation - h,
                    max: pose.translation + h,
                }
            }
            _ => {
                let local = self.local_aabb();
                let half = (local.max - local.min) * Fixed::HALF;
                let mid = (local.max + local.min) * Fixed::HALF;
                let r = pose.rotation.to_mat3();
                let row = |i: usize| {
                    mat_el(&r, i, 0).abs() * half.x
                        + mat_el(&r, i, 1).abs() * half.y
                        + mat_el(&r, i, 2).abs() * half.z
                };
                // One step of slack per axis covers the rounding of the rotation.
                let slack = Fixed::EPSILON + Fixed::EPSILON;
                let e = Vec3::new(row(0) + slack, row(1) + slack, row(2) + slack);
                let c = pose.apply(mid);
                Aabb {
                    min: c - e,
                    max: c + e,
                }
            }
        }
    }

    /// Volume, centroid and unit inertia; zero volume for shapes without one, and for
    /// shapes that are not valid (their sizes could overflow the sums below).
    pub(crate) fn mass_info(&self) -> MassInfo {
        let third = |v: i128| v / 3;
        if !self.is_valid() {
            return MassInfo {
                volume: Hi::ZERO,
                center: Vec3::ZERO,
                unit_inertia: HiMat3::ZERO,
            };
        }
        match self {
            Self::Sphere { radius } => {
                let r2 = sq(*radius);
                let volume = Hi(shr_round(r2 * bits(*radius) * bits(PI) * 4 / 3, 32));
                let i = Hi(sat(r2 * 2 / 5));
                MassInfo {
                    volume,
                    center: Vec3::ZERO,
                    unit_inertia: HiMat3::diagonal(i, i, i),
                }
            }
            Self::Box { half_extents: h } => {
                let volume = Hi(shr_round(bits(h.x) * bits(h.y) * bits(h.z) * 8, 16));
                let (x2, y2, z2) = (sq(h.x), sq(h.y), sq(h.z));
                MassInfo {
                    volume,
                    center: Vec3::ZERO,
                    unit_inertia: HiMat3::diagonal(
                        Hi(sat(third(y2 + z2))),
                        Hi(sat(third(x2 + z2))),
                        Hi(sat(third(x2 + y2))),
                    ),
                }
            }
            Self::Cylinder {
                half_height,
                radius,
            } => {
                let r2 = sq(*radius);
                let volume = Hi(shr_round(r2 * bits(*half_height) * 2 * bits(PI), 32));
                let side = Hi(sat(r2 / 4 + third(sq(*half_height))));
                MassInfo {
                    volume,
                    center: Vec3::ZERO,
                    unit_inertia: HiMat3::diagonal(side, Hi(sat(r2 / 2)), side),
                }
            }
            Self::Capsule {
                half_height,
                radius,
            } => {
                let r2 = sq(*radius);
                let h2 = sq(*half_height);
                let v_cyl = shr_round(r2 * bits(*half_height) * 2 * bits(PI), 32);
                let v_sph = shr_round(r2 * bits(*radius) * bits(PI) * 4 / 3, 32);
                let total = i128::from(v_cyl) + i128::from(v_sph);
                if total <= 0 {
                    return MassInfo {
                        volume: Hi::ZERO,
                        center: Vec3::ZERO,
                        unit_inertia: HiMat3::ZERO,
                    };
                }
                // Inertia per unit mass of each part (Q32), weighted by its volume fraction.
                let cyl_y = r2 / 2;
                let cyl_x = r2 / 4 + third(h2);
                let sph_y = r2 * 2 / 5;
                let sph_x = r2 * 2 / 5 + h2 + bits(*half_height) * bits(*radius) * 3 / 4;
                let mix = |c: i128, s: i128| {
                    Hi(sat((c * i128::from(v_cyl) + s * i128::from(v_sph)) / total))
                };
                let side = mix(cyl_x, sph_x);
                MassInfo {
                    volume: Hi(sat(total)),
                    center: Vec3::ZERO,
                    unit_inertia: HiMat3::diagonal(side, mix(cyl_y, sph_y), side),
                }
            }
            Self::Convex(h) => MassInfo {
                volume: h.volume,
                center: h.center,
                unit_inertia: h.unit_inertia,
            },
            Self::Mesh(_) | Self::HeightField(_) | Self::Plane => MassInfo {
                volume: Hi::ZERO,
                center: Vec3::ZERO,
                unit_inertia: HiMat3::ZERO,
            },
        }
    }

    /// Feeds everything that defines the shape into a digest.
    pub(crate) fn digest(&self, h: &mut crate::math::Fnv) {
        match self {
            Self::Sphere { radius } => {
                h.u32(1);
                h.fixed(*radius);
            }
            Self::Capsule {
                half_height,
                radius,
            } => {
                h.u32(2);
                h.fixed(*half_height);
                h.fixed(*radius);
            }
            Self::Box { half_extents } => {
                h.u32(3);
                h.vec3(*half_extents);
            }
            Self::Cylinder {
                half_height,
                radius,
            } => {
                h.u32(4);
                h.fixed(*half_height);
                h.fixed(*radius);
            }
            Self::Convex(c) => {
                h.u32(5);
                h.u64(c.digest);
            }
            Self::Mesh(m) => {
                h.u32(6);
                h.u64(m.digest);
            }
            Self::HeightField(f) => {
                h.u32(7);
                h.u64(f.digest);
            }
            Self::Plane => h.u32(8),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shape_that_is_not_valid_has_no_mass() {
        let flat = Shape::Box {
            half_extents: Vec3::new(Fixed::ONE, Fixed::ZERO, Fixed::ONE),
        };
        assert!(!flat.is_valid());
        let info = flat.mass_info();
        assert_eq!(info.volume, Hi::ZERO);
        assert_eq!(info.unit_inertia.m, HiMat3::ZERO.m);
        let cube = Shape::Box {
            half_extents: Vec3::splat(Fixed::HALF),
        };
        assert_eq!(cube.mass_info().volume.to_fixed(), Fixed::ONE);
    }
}
