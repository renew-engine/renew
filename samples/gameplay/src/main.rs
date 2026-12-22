//! Fixed scripts for comparing gameplay across targets without a window or an asset pack.
//! Each field folds every tick, so a body coming to rest cannot hide an earlier divergence.

use renew_ai::{EntityId, TokenConfig, TokenPool};
use renew_character::{
    Character, CharacterDesc, CharacterShape, Movement, MovementInput, MovementSettings,
};
use renew_fixed::{Digest, Fixed, Transform3, Vec2, Vec3};
use renew_rigid::{BodyDesc, ColliderDesc, World, WorldConfig};
use renew_rigid2d as plane;
use renew_tilemap::{Grid, Layer, Tile, TileCoord, TileLayer, TileMap, TileSet};
use renew_vehicle::{DriverInput, VehicleDesc, VehicleWorld};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const DT: Fixed = Fixed::from_ratio(1, 64);
const TICKS: i32 = 192;

/// A walker and a car share a ground plane. The walker jumps and the car brakes into a turn.
fn road() -> Result<[u64; 3]> {
    let mut world = World::new(WorldConfig::default());
    let ground = world.create_body(&BodyDesc::fixed());
    world.create_collider(ground, &ColliderDesc::plane())?;
    let mut vehicles = VehicleWorld::new();
    let car = vehicles.spawn(
        &mut world,
        &VehicleDesc::car(),
        Transform3::from_translation(Vec3::Y * Fixed::from_milli(620)),
    )?;
    let shape = CharacterShape::capsule(Fixed::from_milli(280), Fixed::from_milli(1700));
    let mut walker = Character::new(
        &mut world,
        &CharacterDesc::new(shape, Vec3::X * Fixed::from_int(-5)),
    )?;
    let mut movement = Movement::new(MovementSettings::default());
    let [mut bodies, mut walking, mut driving] = [Digest::new(); 3];
    for tick in 0..TICKS {
        vehicles.set_input(
            car,
            DriverInput {
                throttle: if tick < 144 { Fixed::ONE } else { Fixed::ZERO },
                brake: if tick < 144 { Fixed::ZERO } else { Fixed::HALF },
                steer: Fixed::from_ratio(tick.min(96), 384),
                ..DriverInput::default()
            },
        );
        vehicles.update(&mut world, DT);
        world.step(DT);
        let input = MovementInput {
            direction: Vec3::Z,
            jump: (64..72).contains(&tick),
            ..MovementInput::default()
        };
        movement.update(&mut walker, &mut world, &input, DT);
        bodies.write_digest(world.digest());
        walking.write_digest(walker.digest());
        walking.write_digest(movement.digest());
        driving.write_digest(vehicles.digest());
    }
    Ok([bodies.finish(), walking.finish(), driving.finish()])
}

/// Two builders compete for a turn. The winner paints a row and drops a box in its lane.
fn yard() -> Result<[u64; 3]> {
    let mut turns = TokenPool::new(TokenConfig {
        capacity: 1,
        min_hold: 3,
        max_hold: 12,
        cooldown: 4,
        steal: true,
        idle_release: 3,
    });
    let mut map = TileMap::new(Grid::orthogonal(16, 16)?);
    map.add_tile_set(TileSet::new("paint", 16, 16, 2)?)?;
    let layer = map.add_layer(Layer::Tiles(TileLayer::new("rows")))?;
    let mut world = plane::World::new(plane::WorldConfig::default());
    let floor = world.create_body(&plane::BodyDesc::fixed());
    world.create_shape(
        floor,
        &plane::ShapeDesc::segment(Vec2::from_ints(-10, 0), Vec2::from_ints(10, 0)),
    )?;
    let [mut decisions, mut edits, mut boxes] = [Digest::new(); 3];
    for tick in 0..TICKS {
        let now = tick.unsigned_abs().into();
        turns.request(EntityId(1), Fixed::from_int(tick % 17), now);
        turns.request(EntityId(2), Fixed::from_int(tick % 11), now);
        turns.update(now);
        if tick % 16 == 0 {
            let first = turns.holds(EntityId(1));
            let x = if first { -2 } else { 2 };
            let row = tick / 16;
            map.line(
                layer,
                TileCoord::new(0, row),
                TileCoord::new(x, row),
                Tile::new(0, u32::from(first)),
            )?;
            let body = world.create_body(&plane::BodyDesc::dynamic().at(Vec2::from_ints(x, 6)));
            world.create_shape(body, &plane::ShapeDesc::rect(Fixed::HALF, Fixed::HALF))?;
        }
        world.step(DT);
        decisions.write_digest(turns.digest());
        edits.write_digest(map.digest());
        boxes.write_digest(world.digest());
    }
    Ok([decisions.finish(), edits.finish(), boxes.finish()])
}

fn main() -> Result<()> {
    let [rigid, character, vehicle] = road()?;
    let [ai, tilemap, rigid2d] = yard()?;
    println!(
        "{{\"rigid\":\"0x{rigid:016x}\",\"character\":\"0x{character:016x}\",\"vehicle\":\"0x{vehicle:016x}\",\
         \"ai\":\"0x{ai:016x}\",\"tilemap\":\"0x{tilemap:016x}\",\"rigid2d\":\"0x{rigid2d:016x}\"}}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_scripts_repeat_and_each_subsystem_has_its_own_history() -> Result<()> {
        let street = road()?;
        let site = yard()?;
        assert_eq!(street, road()?);
        assert_eq!(site, yard()?);
        let fields = street
            .into_iter()
            .chain(site)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(fields.len(), 6);
        assert!(!fields.contains(&Digest::new().finish()));
        Ok(())
    }
}
