//! The scripted player: waypoints around the circuit and what to do at
//! each (jump, wait for the shuttle, face a direction), turned into the
//! movement layer's input once per tick. Waiting is keyed on the tick
//! through the shuttle's timetable, so a run is the same every time.

use renew_character::MovementInput;
use renew_fixed::{Angle, Fixed, Vec3 as SimVec3};

use super::layout::{DOCK_A, DOCK_B, mm};

/// Which end of the gap the shuttle stands at.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Dock {
    /// Against deck A, the stairs' side.
    A,
    /// Against deck B.
    B,
}

/// What happens when the figure reaches a waypoint.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Then {
    /// Go on to the next waypoint.
    Next,
    /// Press jump and go on.
    Jump,
    /// Stand until the shuttle is docked at that end, then go on.
    Wait(Dock),
    /// Turn to face this many degrees (0 = +Z, 90 = +X) and stay.
    Rest(i32),
}

/// How the follow camera frames the leg toward a waypoint.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Shot {
    /// Direction the camera looks, degrees about +Y (0 = +Z, 90 = +X).
    pub yaw: i32,
    /// Distance behind the focus, millimetres.
    pub distance: i32,
    /// Height above the focus, millimetres.
    pub height: i32,
}

/// One waypoint of the route.
#[derive(Clone, Copy, Debug)]
struct Waypoint {
    /// Where to head, millimetres on the floor plan (x, z).
    to: [i32; 2],
    /// How close counts as arrived, millimetres.
    reach: i32,
    /// Input strength, thousandths of full speed.
    pace: i32,
    then: Then,
    shot: Shot,
}

const fn shot(yaw: i32, distance: i32, height: i32) -> Shot {
    Shot {
        yaw,
        distance,
        height,
    }
}

const fn go(to: [i32; 2], reach: i32, pace: i32, then: Then, shot: Shot) -> Waypoint {
    Waypoint {
        to,
        reach,
        pace,
        then,
        shot,
    }
}

/// Where the figure starts, millimetres (x, z), facing +X, and where
/// it stops again at the end of the lap.
pub(super) const START: [i32; 2] = [-9000, 0];

/// The opening and closing shot: high over the figure on its mark,
/// looking down toward the stairs. The lap starts and ends on it, so
/// the run's last frame cuts to its first.
const CRANE: Shot = shot(100, 2600, 4000);

/// The circuit, clockwise seen from above. The camera stays outside the
/// loop, so the figure crosses the picture from left to right.
const ROUTE: [Waypoint; 15] = [
    // Off the mark while the camera comes down.
    go([-8000, 0], 300, 1000, Then::Next, CRANE),
    // East, up the stairs and along deck A to the gap.
    go([-1300, 0], 250, 1000, Then::Next, shot(150, 4300, 1400)),
    go(
        [650, 0],
        120,
        1000,
        Then::Wait(Dock::A),
        shot(160, 4600, 1500),
    ),
    // Onto the shuttle's middle, and ride it across.
    go(
        [DOCK_A, 0],
        120,
        700,
        Then::Wait(Dock::B),
        shot(176, 5200, 1700),
    ),
    // Off onto deck B, into the crate, and push it off the far end.
    go([6500, 0], 300, 1000, Then::Next, shot(166, 4500, 1400)),
    go([9250, 0], 90, 800, Then::Next, shot(150, 4300, 1400)),
    // Round to the head of the ramp and down it.
    go([8600, -1800], 300, 700, Then::Next, shot(215, 4600, 1700)),
    go([8600, -6000], 350, 1000, Then::Next, shot(245, 4600, 1500)),
    go([8600, -7400], 300, 1000, Then::Next, shot(300, 4400, 1500)),
    // West along the floor, pushing the second crate.
    go([2500, -7400], 120, 800, Then::Next, shot(325, 4300, 1400)),
    // Round the crate on the outside and on to the hurdle.
    go([2700, -8700], 300, 800, Then::Next, shot(335, 4600, 1500)),
    go([-9000, -8200], 450, 1000, Then::Next, shot(350, 4500, 1400)),
    go([-9000, -5600], 200, 1000, Then::Jump, shot(70, 4600, 1200)),
    // Over it and home to the mark, slowing to stop on it.
    go([-9000, -1500], 300, 1000, Then::Next, shot(95, 4500, 1600)),
    go([START[0], START[1]], 4, 700, Then::Rest(90), CRANE),
];

/// How long jump is held once pressed, ticks.
const JUMP_HOLD: u32 = 25;

/// The shuttle's timetable, milliseconds: it stands at A, crosses,
/// stands at B, crosses back. `OFFSET` puts the first stand at A where
/// the figure meets it.
const DWELL: i32 = 1550;
const CROSS: i32 = 1700;
const OFFSET: i32 = 3400;

/// One round trip of the shuttle, milliseconds (6.5 s). The lap with
/// its closing shot lasts four of them, so a run of that length ends
/// with everything in the opening frame where it was.
pub(super) const SHUTTLE_PERIOD: i32 = 2 * (DWELL + CROSS);

/// The shuttle's timetable: where it is `time` seconds into the run
/// (centre, metres along x), and at which dock it stands, with the
/// seconds left there.
pub(super) fn shuttle(time: Fixed) -> (Fixed, Option<(Dock, Fixed)>) {
    let period = mm(SHUTTLE_PERIOD);
    let t = (time + mm(OFFSET)).rem_euclid(period);
    let (a, b) = (mm(DOCK_A), mm(DOCK_B));
    let dwell = mm(DWELL);
    let cross = mm(CROSS);
    if t < dwell {
        (a, Some((Dock::A, dwell - t)))
    } else if t < dwell + cross {
        let s = Fixed::smoothstep(Fixed::ZERO, Fixed::ONE, (t - dwell) / cross);
        (a + (b - a) * s, None)
    } else if t < dwell + cross + dwell {
        (b, Some((Dock::B, dwell + cross + dwell - t)))
    } else {
        let s = Fixed::smoothstep(Fixed::ZERO, Fixed::ONE, (t - dwell - cross - dwell) / cross);
        (b + (a - b) * s, None)
    }
}

/// The scripted player's state.
#[derive(Clone, Debug)]
pub(super) struct Driver {
    index: usize,
    /// Reached the current waypoint and waiting there.
    arrived: bool,
    jump_ticks: u32,
}

impl Driver {
    pub(super) fn new() -> Self {
        Self {
            index: 0,
            arrived: false,
            jump_ticks: 0,
        }
    }

    /// The framing of the leg under way.
    pub(super) fn shot(&self) -> Shot {
        ROUTE[self.index.min(ROUTE.len() - 1)].shot
    }

    /// The input for this tick, with the figure's feet at `position`
    /// and `time` seconds into the run.
    pub(super) fn input(&mut self, position: SimVec3, time: Fixed) -> MovementInput {
        let mut input = MovementInput::default();
        if self.jump_ticks > 0 {
            self.jump_ticks -= 1;
            input.jump = true;
        }
        while let Some(point) = ROUTE.get(self.index) {
            let target = SimVec3::new(mm(point.to[0]), position.y, mm(point.to[1]));
            let offset = target - position;
            let flat = SimVec3::new(offset.x, Fixed::ZERO, offset.z);
            let distance = flat.length();
            if !self.arrived && distance > mm(point.reach) {
                let mut pace = mm(point.pace);
                if let Then::Rest(_) = point.then {
                    // Ease onto the mark: slower the closer it is.
                    pace *= (distance / mm(900)).clamp(Fixed::from_milli(60), Fixed::ONE);
                }
                input.direction = flat.normalize_or_zero() * pace;
                return input;
            }
            self.arrived = true;
            match point.then {
                Then::Next => {}
                Then::Jump => {
                    self.jump_ticks = JUMP_HOLD;
                    input.jump = true;
                }
                Then::Wait(dock) => {
                    let ready = matches!(
                        shuttle(time).1,
                        Some((at, left)) if at == dock && left > mm(700)
                    );
                    if !ready {
                        return input;
                    }
                }
                Then::Rest(degrees) => {
                    input.facing = Some(Angle::from_degrees(degrees));
                    return input;
                }
            }
            self.index += 1;
            self.arrived = false;
        }
        input
    }

    /// Folds the driver's state into `digest`.
    pub(super) fn write_digest(&self, digest: &mut renew_fixed::Digest) {
        digest.write_len(self.index);
        digest.write_bool(self.arrived);
        digest.write_u32(self.jump_ticks);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lap_closes_on_its_start_mark_and_holds_the_opening_shot() {
        let finish = go(START, 4, 700, Then::Rest(90), shot(100, 2600, 4000));
        let mut driver = Driver::new();
        assert_eq!(driver.shot(), finish.shot);
        driver.index = ROUTE.len() - 1;
        let home = SimVec3::new(mm(finish.to[0]), Fixed::ZERO, mm(finish.to[1]));
        let input = driver.input(home, mm(4 * SHUTTLE_PERIOD));
        assert_eq!(input.direction, SimVec3::ZERO);
        assert_eq!(input.facing, Some(Angle::from_degrees(90)));
        assert_eq!(driver.shot(), finish.shot);
        driver.index += 1;
        assert_eq!(driver.input(home, Fixed::ZERO).direction, SimVec3::ZERO);
        assert_eq!(driver.shot(), finish.shot);
    }
}
