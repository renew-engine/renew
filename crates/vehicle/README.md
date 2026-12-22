# renew-vehicle

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/vehicle) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Wheeled vehicles over the rigid-body world: suspension, tyre forces, drivetrain, steering and
brakes. Simulation crate: fixed point only, deterministic, with a `digest()`.

## What exists

- **Chassis and wheels.** A vehicle is a dynamic chassis body in a `renew_rigid::World` with any
  number of wheels and axles. Wheels find the ground by ray cast, sphere cast or a cylinder cast
  turned with the steering (rides up curbs and steps). A sweep that starts inside something
  beside the tyre (a wall it rubs) or meets a face steeper than the slope limit falls back to the
  ray down the wheel's centre line. Wheels standing on a moving body push it back and are carried
  by it (a kinematic body moved to targets included). The chassis body's axis locks are honoured.
- **Suspension** (`suspension`): spring with preload, separate bump and rebound damping, travel
  limits, a progressive bump stop and a hard stop at full bump, anti-roll bars per axle, and
  `SuspensionDesc::tuned` to set a corner up by ride frequency and damping ratio.
- **Tyres** (`tyre`): magic-formula curves for slip ratio and slip angle evaluated in fixed
  point, combined slip on a friction ellipse, load sensitivity, rolling resistance, per-surface
  friction. Slip is carried as contact-patch deflection with a relaxation length, so low-speed
  behaviour is stable and a parked car does not creep.
- **Drivetrain** (`drivetrain`): engine torque curve, idle governor, rev limiter with
  hysteresis, engine braking, a stall speed with an anti-stall clutch, a clutch (manual pedal or
  automatic: it reads the faster of engine and gearbox input, and after a shift or an
  engagement at speed it waits for the engine to be matched, with rev matching, then closes over
  a set time), gearbox with manual or automatic shifting (shift points by gear and by throttle,
  skip shifts, kickdown, coast up-shifts, a timed hand-shift override, road-speed gear choice),
  shift time with fuel cut, reverse and park with a lockout speed for direction changes,
  brake-to-reverse with a hold delay, open / locked / limited-slip axle differentials (preload,
  power and coast locking, viscous) and the same three kinds between driven axles with a torque
  split for all-wheel drive.
- **Brakes and assists** (`assist`): per-axle brake and handbrake torque with
  `VehicleDesc::set_brakes` for a total and a front bias, anti-lock brakes and traction control
  (both read slip against the direction of travel, so they work backwards too), aerodynamic drag
  and lift (downforce) at a centre of pressure.
- **Steering** (`steering`): rate-limited, speed-sensitive lock, Ackermann geometry for any
  number of steered axles (rear steering included).
- **Telemetry** per tick: rpm, gear, shifting, clutch, throttle, limiter, ABS and TCS activity,
  and per wheel the contact point and normal, collider and surface, suspension length and
  compression, load, slip ratio, slip angle, slip speed, skid intensity, spin, steer angle, tyre
  forces and brake torque. `Vehicle::wheel_transform` gives a wheel's pose for drawing.
- **Parking**: a vehicle at rest on fixed ground with no throttle puts its chassis to sleep (an
  upside-down or stranded one too) and wakes on any change of input, when the world wakes the
  body, or when the ground under a wheel moves or goes away. On a moving support it stays awake.
- **Run time**: `Vehicle::set_desc` retunes a vehicle (assists, brakes, tyres, engine, gearbox,
  wheels) keeping its state; `Vehicle::match_speed` brings wheels, gear and engine to a chassis
  given speed; `VehicleDesc::digest` folds the tuning into the world digest.

The parts in `tyre`, `suspension`, `steering`, `drivetrain` and `assist` are descriptions plus
small states with no reference to the vehicle solver; a game can use any of them alone (a tyre
for a bicycle model, a gearbox for an audio-only engine) or replace one.

## The contract

- Call `VehicleWorld::update(world, dt)` once per tick right before `World::step(dt)`, with the
  same `dt`. It reads each chassis and leaves forces on the bodies; it never steps the world.
- Only the rigid world's public API is used: body reads, forces at points, ray and shape casts,
  sleep and wake.
- Each tick the wheel and drivetrain constraints are solved as bounded impulses over the chassis,
  any dynamic body under a wheel, the wheel spins and the engine (Gauss-Seidel, warm started,
  `VehicleDesc::solver_iterations` sweeps). Friction rows are bounded by what the tyre gives at
  its slip times the normal load found in the same solve. The impulses are applied as forces at
  the contact points over the step.
- `VehicleWorld::digest()` covers every vehicle's input, drivetrain, steering, wheel, tyre and
  assist state and the surface table. `VehicleWorld: Clone` for rollback. Same inputs in the same
  order give the same digest.
- Conventions: metres, seconds, kilograms, newtons, radians, engine speed in rpm; local +Z
  forward, +Y up, -X right; positive steering angles turn left, driver steering input +1 turns
  right.
- Defaults (`VehicleDesc::car`, the `Default` of each part) are documented starting points, not
  a model of a particular vehicle.

Measured with `VehicleDesc::car()` (1400 kg, 250 N·m, rear drive) at 64 Hz, `cargo test -p
renew-vehicle -- --nocapture`: 0 to 100 km/h in about 7.3 s with rear slip under 0.04 through
the shifts; 100 to 0 km/h in about 41 m with ABS and 49 m without; held by the handbrake on 10
and 20 degree slopes for 30 s with no measurable movement; a 50 m circle at 17.5 m/s (0.62 g)
with 2.2 degrees of roll; full lock at 10, 20 and 30 m/s without rolling past 3 degrees; a
15 m drop rebounds at 1.4 m/s. About 13 µs per car per tick with ray contact on an idle machine
(release build); cylinder contact costs about 1.2 times that, sphere contact about 1.05 times.
Once warm, a tick allocates nothing in any contact mode (`tests/steady_state.rs`): shape casts
run through a query scratch the vehicle world keeps.

## What is not there

- Suspension is a straight strut: no camber, toe, caster, camber gain, anti-dive or anti-squat
  geometry; no self-aligning torque or steering force feedback signal.
- No tyre temperature, wear or pressure. One contact per wheel.
- Surfaces are per collider; per-triangle surfaces on meshes and height fields are not read.
- No torque converter (an automatic uses the automatic clutch), no engine stall, no engine
  torque reaction on the chassis, no gyroscopic wheel effects.
- A dynamic body under a wheel takes the wheel's loads, but inside the vehicle's own solve it is
  treated as free of its other contacts.
- Wheels are queries, not colliders: something thin that the cast misses passes through a
  wheel. The chassis colliders still collide.
- Game forces on a chassis belong before `VehicleWorld::update`: a load applied after it wakes a
  parked chassis for one unsolved step.
- A chassis with roll locked has no lateral load transfer, so at the grip limit it is neutral
  rather than understeering; tune its grip balance for that.
- No tracked vehicles, and no balance controller for two-wheelers.

## Using renew-vehicle 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-vehicle = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-vehicle --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
