//! The collection of vehicles in one rigid-body world.

use renew_fixed::{Digest, Fixed, Transform3};
use renew_rigid::{BodyHandle, ColliderHandle, World};

use crate::VehicleError;
use crate::desc::VehicleDesc;
use crate::surface::{Surface, SurfaceId, Surfaces};
use crate::vehicle::{DriverInput, Scratch, Vehicle};

/// Names a vehicle: an index and a generation, so a stale handle names nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VehicleHandle {
    index: u32,
    generation: u32,
}

impl VehicleHandle {
    /// A handle that names no vehicle.
    pub const INVALID: Self = Self {
        index: u32::MAX,
        generation: 0,
    };

    /// The slot index.
    #[must_use]
    pub fn index(self) -> u32 {
        self.index
    }

    /// The slot generation.
    #[must_use]
    pub fn generation(self) -> u32 {
        self.generation
    }
}

/// Every vehicle driving in one rigid-body world, the ground surfaces they know, and the
/// memory their tick reuses.
///
/// Call [`VehicleWorld::update`] once per tick right before [`World::step`], with the same
/// `dt`: it reads each chassis, solves wheels and drivetrains, and leaves forces on the
/// bodies for the step to integrate.
#[derive(Clone, Debug, Default)]
pub struct VehicleWorld {
    slots: Vec<Option<Vehicle>>,
    generations: Vec<u32>,
    surfaces: Surfaces,
    scratch: Scratch,
}

impl VehicleWorld {
    /// An empty set of vehicles with one default surface.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a surface to the table; `None` once 65,536 exist.
    pub fn add_surface(&mut self, surface: Surface) -> Option<SurfaceId> {
        self.surfaces.add(surface)
    }

    /// Replaces surface `id` (the default surface is id 0); false if it does not exist.
    pub fn set_surface(&mut self, id: SurfaceId, surface: Surface) -> bool {
        self.surfaces.set(id, surface)
    }

    /// Surface `id`.
    #[must_use]
    pub fn surface(&self, id: SurfaceId) -> Option<&Surface> {
        self.surfaces.get(id)
    }

    /// Makes `collider` surface `id` for every wheel; false if the surface does not exist.
    pub fn set_collider_surface(&mut self, collider: ColliderHandle, id: SurfaceId) -> bool {
        self.surfaces.assign(collider, id)
    }

    /// The surface of `collider`.
    #[must_use]
    pub fn collider_surface(&self, collider: ColliderHandle) -> SurfaceId {
        self.surfaces.of(collider).0
    }

    /// Creates a chassis body at `pose` (origin of the body frame the description uses) and a
    /// vehicle on it.
    ///
    /// # Errors
    /// The description's validation error, [`VehicleError::InvalidChassis`] when it has no
    /// colliders and no inertia, or [`VehicleError::Rigid`] when a collider is refused.
    pub fn spawn(
        &mut self,
        world: &mut World,
        desc: &VehicleDesc,
        pose: Transform3,
    ) -> Result<VehicleHandle, VehicleError> {
        let body = Vehicle::create_chassis(world, desc, pose)?;
        match Vehicle::new(body, desc) {
            Ok(vehicle) => Ok(self.insert(vehicle)),
            Err(e) => {
                world.remove_body(body);
                Err(e)
            }
        }
    }

    /// Makes a vehicle of an existing dynamic body, which keeps its own colliders and mass
    /// properties (the description's chassis part is not used).
    ///
    /// # Errors
    /// [`VehicleError::StaleBody`] unless `chassis` is a live dynamic body, or the
    /// description's validation error.
    pub fn attach(
        &mut self,
        world: &World,
        chassis: BodyHandle,
        desc: &VehicleDesc,
    ) -> Result<VehicleHandle, VehicleError> {
        match world.body(chassis) {
            Some(b) if b.kind() == renew_rigid::BodyKind::Dynamic => {}
            _ => return Err(VehicleError::StaleBody),
        }
        let vehicle = Vehicle::new(chassis, desc)?;
        Ok(self.insert(vehicle))
    }

    fn insert(&mut self, vehicle: Vehicle) -> VehicleHandle {
        if let Some(index) = self.slots.iter().position(Option::is_none) {
            self.slots[index] = Some(vehicle);
            return VehicleHandle {
                index: u32::try_from(index).unwrap_or(u32::MAX),
                generation: self.generations[index],
            };
        }
        self.slots.push(Some(vehicle));
        self.generations.push(0);
        VehicleHandle {
            index: u32::try_from(self.slots.len() - 1).unwrap_or(u32::MAX),
            generation: 0,
        }
    }

    fn slot(&self, handle: VehicleHandle) -> Option<usize> {
        let index = usize::try_from(handle.index).ok()?;
        (self.generations.get(index) == Some(&handle.generation)
            && self.slots.get(index).is_some_and(Option::is_some))
        .then_some(index)
    }

    /// Removes a vehicle, and its chassis body too when `remove_body` is set. False for a
    /// stale handle.
    pub fn remove(&mut self, world: &mut World, handle: VehicleHandle, remove_body: bool) -> bool {
        let Some(index) = self.slot(handle) else {
            return false;
        };
        if let Some(vehicle) = self.slots[index].take()
            && remove_body
        {
            world.remove_body(vehicle.chassis());
        }
        self.generations[index] = self.generations[index].wrapping_add(1);
        true
    }

    /// The vehicle `handle` names.
    #[must_use]
    pub fn vehicle(&self, handle: VehicleHandle) -> Option<&Vehicle> {
        self.slot(handle).and_then(|i| self.slots[i].as_ref())
    }

    /// The vehicle `handle` names, to change.
    pub fn vehicle_mut(&mut self, handle: VehicleHandle) -> Option<&mut Vehicle> {
        self.slot(handle).and_then(|i| self.slots[i].as_mut())
    }

    /// Sets a vehicle's driver input; false for a stale handle.
    pub fn set_input(&mut self, handle: VehicleHandle, input: DriverInput) -> bool {
        match self.vehicle_mut(handle) {
            Some(v) => {
                v.set_input(input);
                true
            }
            None => false,
        }
    }

    /// Every vehicle with its handle, in index order.
    pub fn iter(&self) -> impl Iterator<Item = (VehicleHandle, &Vehicle)> {
        self.slots.iter().enumerate().filter_map(|(i, s)| {
            s.as_ref().map(|v| {
                (
                    VehicleHandle {
                        index: u32::try_from(i).unwrap_or(u32::MAX),
                        generation: self.generations[i],
                    },
                    v,
                )
            })
        })
    }

    /// Number of vehicles.
    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.iter().filter(|s| s.is_some()).count()
    }

    /// Whether there are no vehicles.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// One tick for every vehicle, in index order: call right before `world.step(dt)`.
    ///
    /// Apply game forces and impulses to a chassis before this call, not between it and the
    /// step: a parked vehicle's chassis sleeps, and a load applied after the update wakes it
    /// for a step in which the wheels were not solved (it drops by about `g·dt²`). Applied
    /// before, it wakes the chassis and the wheels carry it as usual.
    pub fn update(&mut self, world: &mut World, dt: Fixed) {
        for vehicle in self.slots.iter_mut().flatten() {
            vehicle.update(world, &self.surfaces, &mut self.scratch, dt);
        }
    }

    /// FNV-1a over every field that affects future ticks: vehicles in index order with their
    /// generations, inputs and drivetrain, wheel and tyre state, and the surfaces.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        d.write_len(self.slots.len());
        for (slot, generation) in self.slots.iter().zip(&self.generations) {
            d.write_u32(*generation);
            match slot {
                Some(v) => {
                    d.write_bool(true);
                    v.digest(&mut d);
                }
                None => d.write_bool(false),
            }
        }
        self.surfaces.digest(&mut d);
        d.finish()
    }
}
