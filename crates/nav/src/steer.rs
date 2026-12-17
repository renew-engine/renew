//! Steering helpers: small pure functions that turn a situation into a
//! desired velocity. All of them work in the navigation plane.

use renew_fixed::{Angle, Fixed, Vec2};
use renew_rng::Rng;

use crate::math::{clamp_length, div_or, length, normalize};

/// Another mover as a steering rule sees it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Neighbour {
    /// Where it is.
    pub position: Vec2,
    /// How it is moving, in units per second.
    pub velocity: Vec2,
}

/// Full speed straight at `target`; zero when already there. Speeds are
/// used as given throughout this module: a negative speed reverses the
/// direction, and a radius of zero or less takes in no neighbours.
#[must_use]
pub fn seek(position: Vec2, target: Vec2, max_speed: Fixed) -> Vec2 {
    normalize(target - position).map_or(Vec2::ZERO, |direction| direction * max_speed)
}

/// Full speed straight away from `threat`; zero when exactly on it.
#[must_use]
pub fn flee(position: Vec2, threat: Vec2, max_speed: Fixed) -> Vec2 {
    seek(threat, position, max_speed)
}

/// Where a mover at `target` with `velocity` will be by the time something
/// travelling at `speed` from `position` could cover the distance between
/// them now: the point to aim at to intercept it.
fn lead(position: Vec2, target: Vec2, velocity: Vec2, speed: Fixed) -> Vec2 {
    let time = div_or(length(target - position), speed, Fixed::ZERO);
    target + velocity * time
}

/// Full speed towards where a moving target is heading, to cut it off
/// rather than trail behind it.
#[must_use]
pub fn pursue(position: Vec2, target: Vec2, target_velocity: Vec2, max_speed: Fixed) -> Vec2 {
    seek(
        position,
        lead(position, target, target_velocity, max_speed),
        max_speed,
    )
}

/// Full speed away from where a moving threat is heading.
#[must_use]
pub fn evade(position: Vec2, threat: Vec2, threat_velocity: Vec2, max_speed: Fixed) -> Vec2 {
    flee(
        position,
        lead(position, threat, threat_velocity, max_speed),
        max_speed,
    )
}

/// A unit heading for aimless walking: `heading` turned by a random angle of
/// at most `max_turn` either way. Call it once per tick (or less often) and
/// feed the result back in; a small `max_turn` gives long lazy curves.
/// A zero `heading` starts off along +x.
#[must_use]
pub fn wander(heading: Vec2, max_turn: Angle, rng: &mut Rng) -> Vec2 {
    // A fraction in [-1, 1) with sixteen bits of resolution.
    let fraction = Fixed::from_bits(i64::from(rng.next_u32() >> 15) - (1 << 16));
    let turned = normalize(heading)
        .unwrap_or(Vec2::X)
        .rotate(max_turn.scale(fraction));
    normalize(turned).unwrap_or(Vec2::X)
}

/// Towards `target`, slowing in proportion to the remaining distance once
/// inside `slow_radius` so the mover comes to rest on the target.
#[must_use]
pub fn arrive(position: Vec2, target: Vec2, max_speed: Fixed, slow_radius: Fixed) -> Vec2 {
    let offset = target - position;
    let distance = length(offset);
    let Some(direction) = normalize(offset) else {
        return Vec2::ZERO;
    };
    let speed = if distance < slow_radius {
        max_speed * div_or(distance, slow_radius, Fixed::ONE)
    } else {
        max_speed
    };
    direction * speed
}

/// Moves `current` towards `desired` without changing it by more than
/// `max_accel * dt`: an acceleration limit.
#[must_use]
pub fn approach_velocity(current: Vec2, desired: Vec2, max_accel: Fixed, dt: Fixed) -> Vec2 {
    current + clamp_length(desired - current, (max_accel * dt).max(Fixed::ZERO))
}

/// A push away from every neighbour closer than `radius`, stronger the
/// closer it is: each contributes a vector of length `1 - distance / radius`
/// pointing away from it.
#[must_use]
pub fn separation(position: Vec2, neighbours: &[Neighbour], radius: Fixed) -> Vec2 {
    neighbours.iter().fold(Vec2::ZERO, |push, other| {
        let away = position - other.position;
        let distance = length(away);
        match normalize(away) {
            Some(direction) if distance < radius => {
                push + direction * (Fixed::ONE - div_or(distance, radius, Fixed::ONE))
            }
            _ => push,
        }
    })
}

/// The offset from `position` to the centre of the neighbours within
/// `radius`; zero when there are none.
#[must_use]
pub fn cohesion(position: Vec2, neighbours: &[Neighbour], radius: Fixed) -> Vec2 {
    let (sum, count) = within(position, neighbours, radius)
        .fold((Vec2::ZERO, 0), |(sum, count), n| {
            (sum + n.position, count + 1)
        });
    if count == 0 {
        Vec2::ZERO
    } else {
        sum * div_or(Fixed::ONE, Fixed::from_int(count), Fixed::ZERO) - position
    }
}

/// The average velocity of the neighbours within `radius`; zero when there
/// are none.
#[must_use]
pub fn alignment(position: Vec2, neighbours: &[Neighbour], radius: Fixed) -> Vec2 {
    let (sum, count) = within(position, neighbours, radius)
        .fold((Vec2::ZERO, 0), |(sum, count), n| {
            (sum + n.velocity, count + 1)
        });
    if count == 0 {
        Vec2::ZERO
    } else {
        sum * div_or(Fixed::ONE, Fixed::from_int(count), Fixed::ZERO)
    }
}

fn within(
    position: Vec2,
    neighbours: &[Neighbour],
    radius: Fixed,
) -> impl Iterator<Item = &Neighbour> {
    let limit = radius.wide_mul(radius);
    neighbours
        .iter()
        .filter(move |n| (n.position - position).length_squared_wide() <= limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use renew_rng::{Seed, StreamId};

    #[test]
    fn pursuit_leads_and_wandering_turns_within_its_limit() {
        let speed = Fixed::from_int(2);
        // A target 4 away crossing at speed 1 is led by 4 / 2 * 1 = 2.
        let aim = pursue(
            Vec2::ZERO,
            Vec2::from_ints(4, 0),
            Vec2::from_ints(0, 1),
            speed,
        );
        assert!(aim.y > Fixed::ZERO && aim.x > aim.y);
        assert_eq!(
            evade(
                Vec2::ZERO,
                Vec2::from_ints(4, 0),
                Vec2::from_ints(0, 1),
                speed
            ),
            -aim
        );
        assert_eq!(
            flee(Vec2::ZERO, Vec2::from_ints(3, 0), speed),
            Vec2::from_ints(-2, 0)
        );

        let mut rng = Rng::new(Seed::from_u64(3), StreamId::from_name("wander"));
        let limit = Angle::from_degrees(10);
        let mut heading = Vec2::X;
        let mut turned = false;
        for _ in 0..200 {
            let next = wander(heading, limit, &mut rng);
            assert!(next.dot(heading) >= limit.cos() - Fixed::from_ratio(1, 1000));
            turned |= next != heading;
            heading = next;
        }
        assert!(turned);
    }

    #[test]
    fn flocking_forces_see_only_neighbours_within_the_radius() {
        let near = |x, vx| Neighbour {
            position: Vec2::from_ints(x, 0),
            velocity: Vec2::from_ints(vx, 0),
        };
        let crowd = [near(2, 4), near(4, 2), near(50, 100)];
        let radius = Fixed::from_int(5);
        // The centre of the two near ones is x = 3, three to the right.
        assert_eq!(cohesion(Vec2::ZERO, &crowd, radius), Vec2::from_ints(3, 0));
        assert_eq!(alignment(Vec2::ZERO, &crowd, radius), Vec2::from_ints(3, 0));
        // Alone, nothing pulls and nothing aligns.
        assert_eq!(cohesion(Vec2::ZERO, &[], radius), Vec2::ZERO);
        assert_eq!(alignment(Vec2::ZERO, &crowd[2..], radius), Vec2::ZERO);
    }
}
