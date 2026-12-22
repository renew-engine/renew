//! Ground surfaces: grip and rolling resistance per collider.

use std::collections::BTreeMap;

use renew_fixed::{Digest, Fixed};
use renew_rigid::ColliderHandle;

/// Index of a surface in a vehicle world's table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SurfaceId(pub u16);

impl SurfaceId {
    /// The surface every collider has until told otherwise.
    pub const DEFAULT: Self = Self(0);
}

/// How a ground surface treats tyres.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Surface {
    /// Multiplies the tyre's friction (1 for dry tarmac).
    pub friction: Fixed,
    /// Rolling resistance coefficient added to the tyre's own (soft ground drags).
    pub rolling_resistance: Fixed,
}

impl Default for Surface {
    /// Friction 1, no added rolling resistance.
    fn default() -> Self {
        Self {
            friction: Fixed::ONE,
            rolling_resistance: Fixed::ZERO,
        }
    }
}

/// The surface table and which collider is which surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Surfaces {
    table: Vec<Surface>,
    colliders: BTreeMap<ColliderHandle, SurfaceId>,
}

impl Default for Surfaces {
    fn default() -> Self {
        Self {
            table: vec![Surface::default()],
            colliders: BTreeMap::new(),
        }
    }
}

impl Surfaces {
    pub(crate) fn add(&mut self, surface: Surface) -> Option<SurfaceId> {
        let id = u16::try_from(self.table.len()).ok()?;
        self.table.push(surface);
        Some(SurfaceId(id))
    }

    pub(crate) fn set(&mut self, id: SurfaceId, surface: Surface) -> bool {
        match self.table.get_mut(usize::from(id.0)) {
            Some(slot) => {
                *slot = surface;
                true
            }
            None => false,
        }
    }

    pub(crate) fn get(&self, id: SurfaceId) -> Option<&Surface> {
        self.table.get(usize::from(id.0))
    }

    pub(crate) fn assign(&mut self, collider: ColliderHandle, id: SurfaceId) -> bool {
        if usize::from(id.0) >= self.table.len() {
            return false;
        }
        if id == SurfaceId::DEFAULT {
            self.colliders.remove(&collider);
        } else {
            self.colliders.insert(collider, id);
        }
        true
    }

    pub(crate) fn of(&self, collider: ColliderHandle) -> (SurfaceId, Surface) {
        let id = self
            .colliders
            .get(&collider)
            .copied()
            .unwrap_or(SurfaceId::DEFAULT);
        (id, self.get(id).copied().unwrap_or_default())
    }

    pub(crate) fn digest(&self, d: &mut Digest) {
        d.write_len(self.table.len());
        for s in &self.table {
            d.write_fixed(s.friction);
            d.write_fixed(s.rolling_resistance);
        }
        d.write_len(self.colliders.len());
        for (c, id) in &self.colliders {
            d.write_u32(c.index());
            d.write_u32(c.generation());
            d.write_u16(id.0);
        }
    }
}
