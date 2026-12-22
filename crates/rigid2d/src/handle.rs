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
    /// Names a body in a [`crate::World`].
    BodyHandle
);
define_handle!(
    /// Names a shape in a [`crate::World`].
    ShapeHandle
);
define_handle!(
    /// Names a joint in a [`crate::World`].
    JointHandle
);
define_handle!(
    /// Names a chain (a run of smooth one-sided segments) in a [`crate::World`].
    ChainHandle
);

#[derive(Clone, Debug)]
struct Slot<T> {
    generation: u32,
    value: Option<T>,
}

/// A slab with generation-checked access and iteration in index order.
///
/// Freed slots are reused last-freed-first, so the index a new item
/// receives is a pure function of the insert and remove history.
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
    /// Inserts a value and returns its (index, generation).
    pub fn insert(&mut self, value: T) -> (u32, u32) {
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

    /// Removes the value at a live (index, generation).
    pub fn remove(&mut self, index: u32, generation: u32) -> Option<T> {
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

    /// The value at a live (index, generation).
    pub fn get(&self, index: u32, generation: u32) -> Option<&T> {
        let slot = self.slots.get(index as usize)?;
        if slot.generation != generation {
            return None;
        }
        slot.value.as_ref()
    }

    /// The value at a live (index, generation), mutably.
    pub fn get_mut(&mut self, index: u32, generation: u32) -> Option<&mut T> {
        let slot = self.slots.get_mut(index as usize)?;
        if slot.generation != generation {
            return None;
        }
        slot.value.as_mut()
    }

    /// The value at an index, whatever its generation.
    #[inline]
    pub fn at(&self, index: u32) -> Option<&T> {
        self.slots.get(index as usize)?.value.as_ref()
    }

    /// The value at an index, whatever its generation, mutably.
    #[inline]
    pub fn at_mut(&mut self, index: u32) -> Option<&mut T> {
        self.slots.get_mut(index as usize)?.value.as_mut()
    }

    /// The generation currently held by a slot.
    #[inline]
    pub fn generation(&self, index: u32) -> u32 {
        self.slots
            .get(index as usize)
            .map_or(0, |slot| slot.generation)
    }

    /// Live values with their (index, generation), in index order.
    pub fn iter(&self) -> impl Iterator<Item = (u32, u32, &T)> {
        self.slots.iter().enumerate().filter_map(|(index, slot)| {
            slot.value
                .as_ref()
                .map(|value| (index as u32, slot.generation, value))
        })
    }

    /// Live values, mutably, in index order.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (u32, &mut T)> {
        self.slots
            .iter_mut()
            .enumerate()
            .filter_map(|(index, slot)| slot.value.as_mut().map(|value| (index as u32, value)))
    }

    /// Number of live values.
    pub fn len(&self) -> usize {
        self.len
    }

    /// One past the highest slot index ever used.
    pub fn capacity_index(&self) -> usize {
        self.slots.len()
    }

    /// Folds slot generations and the free list into a digest, so the
    /// indices future inserts receive are covered.
    pub fn digest_layout(&self, digest: &mut renew_fixed::Digest) {
        digest.write_u64(self.slots.len() as u64);
        for slot in &self.slots {
            digest.write_u32(slot.generation);
            digest.write_bool(slot.value.is_some());
        }
        digest.write_u64(self.free.len() as u64);
        for index in &self.free {
            digest.write_u32(*index);
        }
    }
}
