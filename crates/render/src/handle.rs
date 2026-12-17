//! Generational handles and the slot pools they index.

macro_rules! handle {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name {
            index: u32,
            generation: u32,
        }

        impl $name {
            /// A handle that never resolves.
            pub const INVALID: Self = Self { index: u32::MAX, generation: 0 };

            /// The slot this handle names.
            #[must_use]
            pub const fn index(self) -> u32 {
                self.index
            }

            /// The generation of the slot when the handle was made.
            #[must_use]
            pub const fn generation(self) -> u32 {
                self.generation
            }

            pub(crate) const fn from_parts(index: u32, generation: u32) -> Self {
                Self { index, generation }
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::INVALID
            }
        }
    };
}

handle!(
    /// Names a mesh owned by a renderer.
    MeshHandle
);
handle!(
    /// Names a texture owned by a renderer.
    TextureHandle
);
handle!(
    /// Names a sampler owned by a renderer.
    SamplerHandle
);
handle!(
    /// Names a material owned by a renderer.
    MaterialHandle
);
handle!(
    /// Names an offscreen target a view can render into and a material can sample.
    RenderTargetHandle
);

/// One pool slot.
struct Slot<T> {
    generation: u32,
    value: Option<T>,
}

/// Values behind generational handles, iterated in index order.
pub(crate) struct Pool<T> {
    slots: Vec<Slot<T>>,
    free: Vec<u32>,
}

impl<T> Pool<T> {
    pub(crate) const fn new() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
        }
    }

    /// Stores `value` and returns its slot index and generation.
    pub(crate) fn insert(&mut self, value: T) -> (u32, u32) {
        if let Some(index) = self.free.pop() {
            let slot = &mut self.slots[index as usize];
            slot.value = Some(value);
            (index, slot.generation)
        } else {
            let index = u32::try_from(self.slots.len()).unwrap_or(u32::MAX);
            self.slots.push(Slot {
                generation: 1,
                value: Some(value),
            });
            (index, 1)
        }
    }

    /// The value in `index` if its generation still matches.
    pub(crate) fn get(&self, index: u32, generation: u32) -> Option<&T> {
        let slot = self.slots.get(index as usize)?;
        if slot.generation == generation {
            slot.value.as_ref()
        } else {
            None
        }
    }

    /// Mutable access to the value in `index` if its generation matches.
    pub(crate) fn get_mut(&mut self, index: u32, generation: u32) -> Option<&mut T> {
        let slot = self.slots.get_mut(index as usize)?;
        if slot.generation == generation {
            slot.value.as_mut()
        } else {
            None
        }
    }

    /// Frees the slot, returning what it held.
    pub(crate) fn remove(&mut self, index: u32, generation: u32) -> Option<T> {
        let slot = self.slots.get_mut(index as usize)?;
        if slot.generation != generation {
            return None;
        }
        let value = slot.value.take()?;
        slot.generation = slot.generation.wrapping_add(1).max(1);
        self.free.push(index);
        Some(value)
    }

    /// How many slots exist, live or free.
    pub(crate) fn slot_count(&self) -> usize {
        self.slots.len()
    }

    /// The value in slot `index`, whatever its generation.
    pub(crate) fn slot(&self, index: usize) -> Option<&T> {
        self.slots.get(index).and_then(|slot| slot.value.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_freed_slot_stops_resolving_and_is_reused_with_a_new_generation() {
        let mut pool = Pool::new();
        let (a, ga) = pool.insert("a");
        let (b, gb) = pool.insert("b");
        assert_eq!(pool.get(a, ga), Some(&"a"));
        assert_eq!(pool.remove(a, ga), Some("a"));
        assert_eq!(pool.get(a, ga), None);
        assert_eq!(pool.remove(a, ga), None);
        let (c, gc) = pool.insert("c");
        assert_eq!(c, a);
        assert_ne!(gc, ga);
        assert_eq!(pool.get(b, gb), Some(&"b"));
        assert_eq!(pool.get(c, gc), Some(&"c"));
        // A stale handle cannot reach the new value for writing either.
        assert_eq!(pool.get_mut(a, ga), None);
        *pool.get_mut(c, gc).unwrap() = "d";
        assert_eq!(pool.get(c, gc), Some(&"d"));
    }

    #[test]
    fn a_default_handle_is_the_invalid_one_and_names_nothing() {
        let mut pool: Pool<&str> = Pool::new();
        pool.insert("a");
        let handle = MeshHandle::default();
        assert_eq!(handle, MeshHandle::INVALID);
        assert_eq!(pool.get(handle.index(), handle.generation()), None);
        assert_eq!(MaterialHandle::default(), MaterialHandle::INVALID);
        assert_eq!(TextureHandle::default(), TextureHandle::INVALID);
        assert_eq!(SamplerHandle::default(), SamplerHandle::INVALID);
        assert_eq!(RenderTargetHandle::default(), RenderTargetHandle::INVALID);
    }
}
