//! A typed map of services: one value per type, found by its type.

use core::any::{Any, TypeId, type_name};

use crate::error::AppError;

/// One value per Rust type. Reached as `ctx.resources`.
///
/// This is where a plugin leaves the service it built — a renderer, an
/// asset store, a sound engine — and where a system or the game finds
/// it. There is no global: the map travels inside the context it belongs
/// to.
///
/// Values need not be `Send`; the frame runs on one thread.
#[derive(Default)]
pub struct Resources {
    /// Sorted by type id: lookup is a binary search over a handful of
    /// entries, and two entries can be borrowed mutably at once.
    entries: Vec<(TypeId, Box<dyn Any>)>,
    /// The types in the order they were first inserted, so the map is
    /// torn down newest first: a service may rely on what existed before
    /// it still existing while it drops.
    order: Vec<TypeId>,
}

impl core::fmt::Debug for Resources {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Resources")
            .field("len", &self.entries.len())
            .finish_non_exhaustive()
    }
}

impl Resources {
    /// An empty map.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn position<T: 'static>(&self) -> Result<usize, usize> {
        let id = TypeId::of::<T>();
        self.entries.binary_search_by(|(known, _)| known.cmp(&id))
    }

    /// Insert a value, returning the one of the same type it replaced.
    pub fn insert<T: 'static>(&mut self, value: T) -> Option<T> {
        let boxed: Box<dyn Any> = Box::new(value);
        match self.position::<T>() {
            Ok(at) => {
                let slot = self.entries.get_mut(at)?;
                let previous = core::mem::replace(&mut slot.1, boxed);
                previous.downcast::<T>().ok().map(|old| *old)
            }
            Err(at) => {
                self.entries.insert(at, (TypeId::of::<T>(), boxed));
                self.order.push(TypeId::of::<T>());
                None
            }
        }
    }

    /// The value of type `T`, if one was inserted.
    #[must_use]
    pub fn get<T: 'static>(&self) -> Option<&T> {
        let at = self.position::<T>().ok()?;
        self.entries.get(at)?.1.downcast_ref::<T>()
    }

    /// The value of type `T`, mutably.
    #[must_use]
    pub fn get_mut<T: 'static>(&mut self) -> Option<&mut T> {
        let at = self.position::<T>().ok()?;
        self.entries.get_mut(at)?.1.downcast_mut::<T>()
    }

    /// Two different resources, both mutably. `None` when either is
    /// missing or `A` and `B` are the same type.
    #[must_use]
    pub fn get2_mut<A: 'static, B: 'static>(&mut self) -> Option<(&mut A, &mut B)> {
        let a = self.position::<A>().ok()?;
        let b = self.position::<B>().ok()?;
        let [first, second] = self.entries.get_disjoint_mut([a, b]).ok()?;
        Some((first.1.downcast_mut::<A>()?, second.1.downcast_mut::<B>()?))
    }

    /// Three different resources, all mutably. `None` when any is
    /// missing or two of the types are the same.
    #[must_use]
    pub fn get3_mut<A: 'static, B: 'static, C: 'static>(
        &mut self,
    ) -> Option<(&mut A, &mut B, &mut C)> {
        let a = self.position::<A>().ok()?;
        let b = self.position::<B>().ok()?;
        let c = self.position::<C>().ok()?;
        let [first, second, third] = self.entries.get_disjoint_mut([a, b, c]).ok()?;
        Some((
            first.1.downcast_mut::<A>()?,
            second.1.downcast_mut::<B>()?,
            third.1.downcast_mut::<C>()?,
        ))
    }

    /// Take the boxed value of the type `id` out of the map, box and
    /// all: taking and returning it this way moves a pointer and
    /// allocates nothing.
    pub(crate) fn take_boxed(&mut self, id: TypeId) -> Option<Box<dyn Any>> {
        let at = self
            .entries
            .binary_search_by(|(known, _)| known.cmp(&id))
            .ok()?;
        Some(self.entries.remove(at).1)
    }

    /// Put back a box taken with [`Resources::take_boxed`]. A value of
    /// the same type inserted meanwhile is replaced.
    pub(crate) fn put_boxed(&mut self, id: TypeId, boxed: Box<dyn Any>) {
        match self.entries.binary_search_by(|(known, _)| known.cmp(&id)) {
            Ok(at) => {
                if let Some(slot) = self.entries.get_mut(at) {
                    slot.1 = boxed;
                }
            }
            Err(at) => {
                self.entries.insert(at, (id, boxed));
                if !self.order.contains(&id) {
                    self.order.push(id);
                }
            }
        }
    }

    /// Take the value of type `T` out of the map.
    pub fn remove<T: 'static>(&mut self) -> Option<T> {
        let at = self.position::<T>().ok()?;
        let (id, boxed) = self.entries.remove(at);
        self.order.retain(|known| *known != id);
        boxed.downcast::<T>().ok().map(|value| *value)
    }

    /// Whether a value of type `T` is present.
    #[must_use]
    pub fn contains<T: 'static>(&self) -> bool {
        self.position::<T>().is_ok()
    }

    /// Insert `make()` unless a value of type `T` is already present.
    /// Returns whether it inserted.
    pub fn init_with<T: 'static>(&mut self, make: impl FnOnce() -> T) -> bool {
        match self.position::<T>() {
            Ok(_) => false,
            Err(at) => {
                self.entries
                    .insert(at, (TypeId::of::<T>(), Box::new(make())));
                self.order.push(TypeId::of::<T>());
                true
            }
        }
    }

    /// The value of type `T`, or an error naming the type.
    ///
    /// # Errors
    ///
    /// [`AppError::MissingResource`] when nothing inserted a `T`.
    pub fn require<T: 'static>(&self) -> Result<&T, AppError> {
        self.get::<T>().ok_or(AppError::MissingResource {
            type_name: type_name::<T>(),
        })
    }

    /// The value of type `T` mutably, or an error naming the type.
    ///
    /// # Errors
    ///
    /// [`AppError::MissingResource`] when nothing inserted a `T`.
    pub fn require_mut<T: 'static>(&mut self) -> Result<&mut T, AppError> {
        self.get_mut::<T>().ok_or(AppError::MissingResource {
            type_name: type_name::<T>(),
        })
    }

    /// How many resources are held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Drop every resource, the most recently inserted type first.
    pub(crate) fn clear(&mut self) {
        let order = core::mem::take(&mut self.order);
        for id in order.iter().rev() {
            drop(self.take_boxed(*id));
        }
        while self.entries.pop().is_some() {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resources_are_dropped_newest_first() {
        use std::cell::RefCell;
        use std::rc::Rc;
        struct Noisy(&'static str, Rc<RefCell<Vec<&'static str>>>);
        impl Drop for Noisy {
            fn drop(&mut self) {
                self.1.borrow_mut().push(self.0);
            }
        }
        struct A(#[expect(dead_code, reason = "held for its drop")] Noisy);
        struct B(#[expect(dead_code, reason = "held for its drop")] Noisy);
        struct C(#[expect(dead_code, reason = "held for its drop")] Noisy);
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut resources = Resources::new();
        resources.insert(C(Noisy("c", Rc::clone(&log))));
        resources.insert(A(Noisy("a", Rc::clone(&log))));
        resources.insert(B(Noisy("b", Rc::clone(&log))));
        resources.clear();
        assert_eq!(*log.borrow(), ["b", "a", "c"]);
    }

    #[test]
    fn values_are_found_by_type_and_replaced_by_type() {
        let mut resources = Resources::new();
        assert!(resources.is_empty());
        assert_eq!(resources.insert(7_u32), None);
        assert_eq!(resources.insert("text".to_string()), None);
        assert_eq!(resources.insert(9_u32), Some(7));
        assert_eq!(resources.get::<u32>(), Some(&9));
        assert_eq!(resources.len(), 2);
        *resources.get_mut::<u32>().unwrap() += 1;
        assert_eq!(resources.remove::<u32>(), Some(10));
        assert!(!resources.contains::<u32>());
        assert!(matches!(
            resources.require::<u32>(),
            Err(AppError::MissingResource { type_name: "u32" })
        ));
    }

    #[test]
    fn two_resources_borrow_mutably_together_and_one_type_twice_does_not() {
        let mut resources = Resources::new();
        resources.insert(1_u8);
        resources.insert(2_u16);
        let (a, b) = resources.get2_mut::<u8, u16>().unwrap();
        *a += 10;
        *b += 20;
        assert_eq!(resources.get::<u8>(), Some(&11));
        assert_eq!(resources.get::<u16>(), Some(&22));
        assert!(resources.get2_mut::<u8, u8>().is_none());
        assert!(resources.get2_mut::<u8, u64>().is_none());
        assert!(resources.init_with(|| 5_u64));
        assert!(!resources.init_with(|| 6_u64));
        assert_eq!(resources.get::<u64>(), Some(&5));
    }
}
