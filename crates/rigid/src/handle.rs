//! Generational handles and the index-ordered slab they address.

macro_rules! define_handle {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name {
            index: u32,
            generation: u32,
        }

        impl $name {
            /// A handle that never names anything.
            pub const INVALID: Self = Self {
                index: u32::MAX,
                generation: u32::MAX,
            };

            /// Builds a handle from its slot index and generation.
            #[must_use]
            pub const fn from_parts(index: u32, generation: u32) -> Self {
                Self { index, generation }
            }

            /// The slot index; iteration over the world visits these in ascending order.
            #[must_use]
            pub const fn index(self) -> u32 {
                self.index
            }

            /// The generation of the slot this handle was minted for.
            #[must_use]
            pub const fn generation(self) -> u32 {
                self.generation
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::INVALID
            }
        }
    };
}

define_handle!(
    /// Names a rigid body in a [`crate::World`].
    BodyHandle
);
define_handle!(
    /// Names a collider in a [`crate::World`].
    ColliderHandle
);
define_handle!(
    /// Names a joint in a [`crate::World`].
    JointHandle
);

#[derive(Clone, Debug)]
struct Slot<T> {
    generation: u32,
    value: Option<T>,
}

/// A slab with generation-checked access and iteration in index order.
///
/// Freed slots are reused last-freed-first, which makes the index a new
/// item receives a pure function of the insert/remove history.
#[derive(Clone, Debug)]
pub(crate) struct Arena<T> {
    slots: Vec<Slot<T>>,
    free: Vec<u32>,
    len: usize,
}

impl<T> Default for Arena<T> {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
            len: 0,
        }
    }
}

impl<T> Arena<T> {
    /// Stores `value` and returns its `(index, generation)`.
    pub(crate) fn insert(&mut self, value: T) -> (u32, u32) {
        self.len += 1;
        if let Some(index) = self.free.pop() {
            let slot = &mut self.slots[index as usize];
            slot.value = Some(value);
            return (index, slot.generation);
        }
        let index = u32::try_from(self.slots.len()).unwrap_or(u32::MAX);
        self.slots.push(Slot {
            generation: 0,
            value: Some(value),
        });
        (index, 0)
    }

    /// Removes the item if the generation matches.
    pub(crate) fn remove(&mut self, index: u32, generation: u32) -> Option<T> {
        let slot = self.slots.get_mut(index as usize)?;
        if slot.generation != generation || slot.value.is_none() {
            return None;
        }
        let value = slot.value.take();
        slot.generation = slot.generation.wrapping_add(1);
        self.free.push(index);
        self.len -= 1;
        value
    }

    /// The item, if the generation matches.
    pub(crate) fn get(&self, index: u32, generation: u32) -> Option<&T> {
        let slot = self.slots.get(index as usize)?;
        if slot.generation == generation {
            slot.value.as_ref()
        } else {
            None
        }
    }

    /// The item, mutably, if the generation matches.
    pub(crate) fn get_mut(&mut self, index: u32, generation: u32) -> Option<&mut T> {
        let slot = self.slots.get_mut(index as usize)?;
        if slot.generation == generation {
            slot.value.as_mut()
        } else {
            None
        }
    }

    /// The live item in a slot, whatever its generation.
    pub(crate) fn at(&self, index: u32) -> Option<&T> {
        self.slots.get(index as usize)?.value.as_ref()
    }

    /// The live item in a slot, mutably, whatever its generation.
    pub(crate) fn at_mut(&mut self, index: u32) -> Option<&mut T> {
        self.slots.get_mut(index as usize)?.value.as_mut()
    }

    /// The current generation of a slot (zero for a slot never used).
    pub(crate) fn generation_at(&self, index: u32) -> u32 {
        self.slots.get(index as usize).map_or(0, |s| s.generation)
    }

    /// Hashes what decides the handle a future insert returns: the slot count, every
    /// slot's generation and whether it is in use, and the free list in pop order.
    pub(crate) fn digest_slots(&self, h: &mut crate::math::Fnv) {
        h.u64(self.slots.len() as u64);
        for slot in &self.slots {
            h.u32(slot.generation);
            h.bool(slot.value.is_some());
        }
        h.u64(self.free.len() as u64);
        for index in &self.free {
            h.u32(*index);
        }
    }

    /// Number of live items.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Number of slots, live or free.
    pub(crate) fn slot_count(&self) -> usize {
        self.slots.len()
    }

    /// Live items as `(index, generation, item)` in ascending index order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (u32, u32, &T)> {
        self.slots.iter().enumerate().filter_map(|(i, s)| {
            s.value
                .as_ref()
                .map(|v| (u32::try_from(i).unwrap_or(u32::MAX), s.generation, v))
        })
    }

    /// Live items, mutably, as `(index, generation, item)` in ascending index order.
    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = (u32, u32, &mut T)> {
        self.slots.iter_mut().enumerate().filter_map(|(i, s)| {
            let generation = s.generation;
            s.value
                .as_mut()
                .map(|v| (u32::try_from(i).unwrap_or(u32::MAX), generation, v))
        })
    }
}
