//! Drivetrain parts: engine (torque curve, idle governor, rev limiter, engine braking),
//! clutch, gearbox (manual and automatic shifting with a shift time) and differentials (open,
//! locked, limited slip).
//!
//! Each part is a description plus a small state. The parts say what torque is available and
//! what ratio connects what; how the rotating parts are then held together is the solver's
//! business (see the crate documentation).

use renew_fixed::{Digest, Fixed};

/// Revolutions per minute per radian per second, 30/π.
const RPM_PER_RAD: Fixed = Fixed::from_bits(625_827);

/// Engine speed in rpm from angular velocity in rad/s.
#[must_use]
pub fn rad_to_rpm(angular_velocity: Fixed) -> Fixed {
    angular_velocity * RPM_PER_RAD
}

/// Angular velocity in rad/s from engine speed in rpm.
#[must_use]
pub fn rpm_to_rad(rpm: Fixed) -> Fixed {
    rpm.div_or_zero(RPM_PER_RAD)
}

/// An internal-combustion engine (or anything with a torque curve).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EngineDesc {
    /// Full-throttle torque: `(rpm, N·m)` points in ascending rpm, linear between them and
    /// held flat beyond the ends.
    pub torque_curve: Vec<(Fixed, Fixed)>,
    /// Speed the idle governor holds with the throttle closed, rpm.
    pub idle_rpm: Fixed,
    /// Speed at which the rev limiter cuts the fuel, rpm.
    pub limiter_rpm: Fixed,
    /// How far below `limiter_rpm` the fuel returns, rpm.
    pub limiter_hysteresis: Fixed,
    /// Speed below which the engine would stall, rpm: the anti-stall clutch opens on the way
    /// down to it.
    pub stall_rpm: Fixed,
    /// Rotating inertia of the engine and flywheel, kg·m².
    pub inertia: Fixed,
    /// Friction torque with the throttle closed (engine braking) at zero rpm, N·m.
    pub friction_torque: Fixed,
    /// Friction torque added per 1000 rpm, N·m.
    pub friction_per_krpm: Fixed,
}

impl Default for EngineDesc {
    /// A 2-litre-class petrol curve peaking at 250 N·m by 4500 rpm, idle 900, stall 500,
    /// limiter 7000.
    fn default() -> Self {
        let p = |rpm: i32, nm: i32| (Fixed::from_int(rpm), Fixed::from_int(nm));
        Self {
            torque_curve: vec![
                p(0, 120),
                p(1000, 170),
                p(2500, 225),
                p(4500, 250),
                p(6000, 235),
                p(7000, 200),
            ],
            idle_rpm: Fixed::from_int(900),
            limiter_rpm: Fixed::from_int(7000),
            limiter_hysteresis: Fixed::from_int(250),
            stall_rpm: Fixed::from_int(500),
            inertia: Fixed::from_ratio(1, 5),
            friction_torque: Fixed::from_int(15),
            friction_per_krpm: Fixed::from_int(5),
        }
    }
}

impl EngineDesc {
    /// Full-throttle torque at `rpm`, N·m.
    #[must_use]
    pub fn max_torque(&self, rpm: Fixed) -> Fixed {
        let curve = &self.torque_curve;
        let Some(&(first_rpm, first)) = curve.first() else {
            return Fixed::ZERO;
        };
        if rpm <= first_rpm {
            return first;
        }
        for pair in curve.windows(2) {
            let (r0, t0) = pair[0];
            let (r1, t1) = pair[1];
            if rpm <= r1 {
                return t0.lerp(t1, rpm.inverse_lerp(r0, r1));
            }
        }
        curve.last().map_or(Fixed::ZERO, |&(_, t)| t)
    }

    /// The largest torque on the curve, N·m.
    #[must_use]
    pub fn peak_torque(&self) -> Fixed {
        self.torque_curve
            .iter()
            .map(|&(_, t)| t)
            .max()
            .unwrap_or(Fixed::ZERO)
    }

    /// Engine braking torque at `rpm` with the throttle closed, N·m (positive, opposing
    /// rotation).
    #[must_use]
    pub fn friction(&self, rpm: Fixed) -> Fixed {
        self.friction_torque
            + self
                .friction_per_krpm
                .mul_div(rpm.max(Fixed::ZERO), Fixed::from_int(1000))
    }

    /// Net torque at `rpm` and `throttle` (0..=1): the throttle's share of the curve less the
    /// closed-throttle share of the friction.
    #[must_use]
    pub fn torque(&self, rpm: Fixed, throttle: Fixed) -> Fixed {
        let t = throttle.clamp(Fixed::ZERO, Fixed::ONE);
        t * self.max_torque(rpm) - (Fixed::ONE - t) * self.friction(rpm)
    }
}

/// Engine state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Engine {
    /// Crankshaft angular velocity, rad/s.
    pub angular_velocity: Fixed,
    /// Whether the rev limiter is cutting the fuel.
    pub limiter: bool,
}

impl Engine {
    /// An engine idling.
    #[must_use]
    pub fn idling(desc: &EngineDesc) -> Self {
        Self {
            angular_velocity: rpm_to_rad(desc.idle_rpm),
            limiter: false,
        }
    }

    /// Engine speed, rpm.
    #[must_use]
    pub fn rpm(&self) -> Fixed {
        rad_to_rpm(self.angular_velocity)
    }

    /// The throttle the engine actually runs: the driver's, raised by the idle governor so the
    /// engine (with the clutch open) reaches idle speed within `dt`, and cut to zero while the
    /// rev limiter is active. Updates the limiter.
    pub fn effective_throttle(&mut self, desc: &EngineDesc, throttle: Fixed, dt: Fixed) -> Fixed {
        let rpm = self.rpm();
        if rpm >= desc.limiter_rpm {
            self.limiter = true;
        } else if rpm < desc.limiter_rpm - desc.limiter_hysteresis {
            self.limiter = false;
        }
        if self.limiter {
            return Fixed::ZERO;
        }
        let throttle = throttle.clamp(Fixed::ZERO, Fixed::ONE);
        // Deadbeat idle control: the torque that brings the free engine to idle speed in one
        // step (and holds it there against its friction).
        let shortfall = rpm_to_rad(desc.idle_rpm) - self.angular_velocity;
        if dt <= Fixed::ZERO {
            return throttle;
        }
        let friction = desc.friction(rpm);
        let needed = desc.inertia.mul_div(shortfall, dt) + friction;
        let idle = needed
            .div_or_zero(desc.max_torque(rpm) + friction)
            .clamp(Fixed::ZERO, Fixed::ONE);
        throttle.max(idle)
    }

    /// Folds the state into a digest.
    pub fn digest(&self, d: &mut Digest) {
        d.write_fixed(self.angular_velocity);
        d.write_bool(self.limiter);
    }
}

/// The clutch between engine and gearbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ClutchDesc {
    /// Torque the clutch carries fully engaged before it slips, N·m.
    pub max_torque: Fixed,
    /// With an automatic clutch, the speed at which it is fully engaged, rpm. It reads the
    /// faster of the engine and the gearbox input: open at idle with the car stopped, closing
    /// linearly up to here as either the engine or the road speed rises.
    pub engage_rpm: Fixed,
    /// Whether the clutch is worked automatically (always so with an automatic gearbox).
    pub automatic: bool,
    /// With an automatic clutch, the time a gear engagement (after a shift, or into gear at
    /// speed) takes to close the clutch once the engine has been brought to the gearbox's
    /// speed, seconds; it starts from the torque the engine makes.
    pub engage_time: Fixed,
    /// Opens the clutch as the engine falls from idle toward its stall speed, so a held
    /// vehicle in gear slips the clutch instead of dragging the engine to a stop.
    pub anti_stall: bool,
}

impl Default for ClutchDesc {
    /// 325 N·m (1.3 times the default engine's peak), automatic, closed by 1800 rpm, 0.3 s
    /// engagement, anti-stall.
    fn default() -> Self {
        Self {
            max_torque: Fixed::from_int(325),
            engage_rpm: Fixed::from_int(1800),
            automatic: true,
            engage_time: Fixed::from_ratio(3, 10),
            anti_stall: true,
        }
    }
}

impl ClutchDesc {
    /// Engagement 0..=1 of an automatic clutch at `rpm` (the faster of engine and gearbox
    /// input) for an engine idling at `idle_rpm`.
    #[must_use]
    pub fn automatic_engagement(&self, rpm: Fixed, idle_rpm: Fixed) -> Fixed {
        if self.engage_rpm <= idle_rpm {
            return if rpm > idle_rpm {
                Fixed::ONE
            } else {
                Fixed::ZERO
            };
        }
        rpm.inverse_lerp(idle_rpm, self.engage_rpm)
            .clamp(Fixed::ZERO, Fixed::ONE)
    }

    /// The share of engagement anti-stall leaves at engine speed `rpm`: one at and above
    /// idle, falling to zero at the stall speed (always one without anti-stall).
    #[must_use]
    pub fn anti_stall_factor(&self, rpm: Fixed, stall_rpm: Fixed, idle_rpm: Fixed) -> Fixed {
        if !self.anti_stall || idle_rpm <= stall_rpm {
            return Fixed::ONE;
        }
        rpm.inverse_lerp(stall_rpm, idle_rpm)
            .clamp(Fixed::ZERO, Fixed::ONE)
    }
}

/// How gears are chosen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ShiftMode {
    /// The driver shifts.
    Manual,
    /// The gearbox shifts by road speed; the driver picks drive, neutral, reverse or park,
    /// and may shift up or down by hand for a while.
    #[default]
    Automatic,
}

/// The gearbox and final drive.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GearboxDesc {
    /// Forward ratios, first gear first (engine turns per output turn).
    pub ratios: Vec<Fixed>,
    /// Reverse ratio (a positive number; the direction is applied for you).
    pub reverse_ratio: Fixed,
    /// Final drive ratio, multiplied into every gear.
    pub final_drive: Fixed,
    /// Time a shift takes, seconds: the clutch is open and no gear is engaged.
    pub shift_time: Fixed,
    /// Manual or automatic.
    pub mode: ShiftMode,
    /// Automatic: shift up above this engine speed, rpm.
    pub shift_up_rpm: Fixed,
    /// Automatic: shift down below this engine speed, rpm.
    pub shift_down_rpm: Fixed,
    /// Automatic: per-gear `(up, down)` speeds in rpm, first gear first; gears past the end of
    /// the list use `shift_up_rpm` and `shift_down_rpm`.
    pub shift_points: Vec<(Fixed, Fixed)>,
    /// Automatic: the up-shift speed with the throttle closed, rpm; the speed used moves
    /// linearly to the full-throttle one with the throttle, so a gently driven car runs in a
    /// high gear at low engine speed.
    pub light_shift_up_rpm: Fixed,
    /// Automatic: the down-shift speed with the throttle closed, rpm (moves with the throttle
    /// the same way).
    pub light_shift_down_rpm: Fixed,
    /// Automatic: least time between two shifts, seconds.
    pub shift_cooldown: Fixed,
    /// Automatic: throttle at or above which the gearbox kicks down (above 1: never).
    pub kickdown_throttle: Fixed,
    /// Automatic: a kickdown picks the lowest gear that keeps the engine below this, rpm.
    pub kickdown_rpm: Fixed,
    /// Automatic: after the driver shifts up or down by hand, the gearbox leaves the gear
    /// alone for this long, seconds.
    pub manual_hold: Fixed,
    /// With an automatic clutch: the torque (N·m) the shift controller may use to bring the
    /// engine to the new gear's speed while the clutch is open (a throttle blip or ignition
    /// cut); zero leaves the engine to its own friction.
    pub rev_match_torque: Fixed,
    /// A change of direction (reverse while rolling forward, a forward gear while rolling
    /// backward, park while moving) is held back until the speed is below this, m/s.
    pub reverse_lockout_speed: Fixed,
    /// Automatic: holding the brake at a standstill selects reverse, and in reverse the
    /// pedals swap (the brake pedal drives backwards, the throttle brakes), the common
    /// arcade control scheme.
    pub brake_reverses: bool,
    /// With `brake_reverses`: how long the brake must be held at a standstill, seconds.
    pub reverse_delay: Fixed,
}

impl Default for GearboxDesc {
    /// Six speeds 3.5 .. 0.75, reverse 3.3, final drive 3.7, 0.25 s shifts, automatic
    /// between 2500 and 6200 rpm at full throttle (1300 and 2800 with the throttle closed) with
    /// kickdown at full throttle below 5200 rpm, 4 s manual
    /// hold, 200 N·m rev matching, direction changes below 1.5 m/s; reverse is selected by
    /// the driver.
    fn default() -> Self {
        let r = |n: i32| Fixed::from_ratio(n, 100);
        Self {
            ratios: vec![r(350), r(220), r(150), r(115), r(92), r(75)],
            reverse_ratio: r(330),
            final_drive: r(370),
            shift_time: Fixed::from_ratio(1, 4),
            mode: ShiftMode::Automatic,
            shift_up_rpm: Fixed::from_int(6200),
            shift_down_rpm: Fixed::from_int(2500),
            shift_points: Vec::new(),
            light_shift_up_rpm: Fixed::from_int(2800),
            light_shift_down_rpm: Fixed::from_int(1300),
            shift_cooldown: Fixed::from_ratio(3, 4),
            kickdown_throttle: Fixed::from_ratio(95, 100),
            kickdown_rpm: Fixed::from_int(5200),
            manual_hold: Fixed::from_int(4),
            rev_match_torque: Fixed::from_int(200),
            reverse_lockout_speed: Fixed::from_ratio(3, 2),
            brake_reverses: false,
            reverse_delay: Fixed::from_ratio(3, 10),
        }
    }
}

impl GearboxDesc {
    /// Total signed ratio of `gear` (−1 reverse, 0 neutral, 1.. forward), final drive
    /// included; zero for neutral or a gear that does not exist.
    #[must_use]
    pub fn ratio(&self, gear: i32) -> Fixed {
        match gear {
            0 => Fixed::ZERO,
            g if g < 0 => -self.reverse_ratio * self.final_drive,
            g => usize::try_from(g - 1)
                .ok()
                .and_then(|i| self.ratios.get(i))
                .map_or(Fixed::ZERO, |&r| r * self.final_drive),
        }
    }

    /// The highest forward gear.
    #[must_use]
    pub fn top_gear(&self) -> i32 {
        i32::try_from(self.ratios.len()).unwrap_or(i32::MAX)
    }

    fn points(&self, gear: i32) -> (Fixed, Fixed) {
        usize::try_from(gear - 1)
            .ok()
            .and_then(|i| self.shift_points.get(i).copied())
            .unwrap_or((self.shift_up_rpm, self.shift_down_rpm))
    }

    /// The automatic's up-shift speed in `gear`, rpm.
    #[must_use]
    pub fn up_rpm(&self, gear: i32) -> Fixed {
        self.points(gear).0
    }

    /// The automatic's down-shift speed in `gear`, rpm.
    #[must_use]
    pub fn down_rpm(&self, gear: i32) -> Fixed {
        self.points(gear).1
    }

    /// Engine speed in `gear` with the gearbox output turning at `output_speed` rad/s, rpm.
    #[must_use]
    pub fn rpm_in(&self, gear: i32, output_speed: Fixed) -> Fixed {
        rad_to_rpm((output_speed * self.ratio(gear)).abs())
    }

    /// The forward gear an automatic picks for an output speed: the lowest that keeps the
    /// engine below nine tenths of its up-shift speed (or the top gear).
    #[must_use]
    pub fn drive_gear(&self, output_speed: Fixed) -> i32 {
        let top = self.top_gear();
        let mut gear = 1;
        while gear < top
            && self.rpm_in(gear, output_speed) > self.up_rpm(gear) * Fixed::from_ratio(9, 10)
        {
            gear += 1;
        }
        gear
    }
}

/// A gear change held back until the vehicle is slow enough.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PendingShift {
    /// Nothing waiting.
    #[default]
    None,
    /// This gear.
    Gear(i32),
    /// Park.
    Park,
}

/// Gearbox state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Gearbox {
    /// The gear engaged, or the gear being left while shifting.
    engaged: i32,
    /// The gear being shifted into.
    selected: i32,
    /// Time left of the shift in progress, seconds.
    timer: Fixed,
    /// Time left before an automatic shift may start, seconds.
    cooldown: Fixed,
    /// Time left of a driver's hold on the automatic, seconds.
    hold: Fixed,
    /// Whether the parking pawl is in.
    parked: bool,
    /// A change waiting for the vehicle to slow.
    pending: PendingShift,
    /// How long the brake has been held at a standstill (brake-to-reverse), seconds.
    reverse_timer: Fixed,
}

impl Gearbox {
    /// A gearbox in `gear`.
    #[must_use]
    pub fn in_gear(gear: i32) -> Self {
        Self {
            engaged: gear,
            selected: gear,
            ..Self::default()
        }
    }

    /// The gear: the one being shifted into while shifting (0 when parked).
    #[must_use]
    pub fn gear(&self) -> i32 {
        self.selected
    }

    /// Whether a shift is in progress (no gear engaged).
    #[must_use]
    pub fn is_shifting(&self) -> bool {
        self.timer > Fixed::ZERO
    }

    /// Whether the parking pawl holds the output shaft.
    #[must_use]
    pub fn is_parked(&self) -> bool {
        self.parked
    }

    /// The change waiting for the vehicle to slow.
    #[must_use]
    pub fn pending(&self) -> PendingShift {
        self.pending
    }

    /// The ratio connecting engine and wheels now: zero while shifting or in neutral.
    #[must_use]
    pub fn ratio(&self, desc: &GearboxDesc) -> Fixed {
        if self.is_shifting() {
            Fixed::ZERO
        } else {
            desc.ratio(self.engaged)
        }
    }

    /// Starts a shift into `gear`; false (nothing happens) if it does not exist or is
    /// already selected. Shifts into or out of neutral are immediate. Takes the pawl out.
    pub fn shift_to(&mut self, desc: &GearboxDesc, gear: i32) -> bool {
        if gear < -1 || gear > desc.top_gear() {
            return false;
        }
        let unparked = core::mem::take(&mut self.parked);
        if gear == self.selected {
            return unparked;
        }
        self.selected = gear;
        if gear == 0 || self.engaged == 0 {
            self.engaged = gear;
            self.timer = Fixed::ZERO;
        } else {
            self.timer = desc.shift_time.max(Fixed::ZERO);
            if self.timer == Fixed::ZERO {
                self.engaged = gear;
            }
        }
        self.cooldown = desc.shift_cooldown.max(self.timer);
        true
    }

    /// Whether a change to `pending` goes against the motion at `forward_speed` m/s (and so
    /// waits for the vehicle to slow).
    #[must_use]
    pub fn is_against(desc: &GearboxDesc, pending: PendingShift, forward_speed: Fixed) -> bool {
        let lockout = desc.reverse_lockout_speed.max(Fixed::ZERO);
        match pending {
            PendingShift::None => false,
            PendingShift::Park => forward_speed.abs() > lockout,
            PendingShift::Gear(g) => {
                (g < 0 && forward_speed > lockout) || (g > 0 && forward_speed < -lockout)
            }
        }
    }

    /// The driver selects `gear`, or park, while the vehicle moves at `forward_speed` m/s.
    /// A change of direction (or park) above `reverse_lockout_speed` waits until the speed
    /// falls below it. Returns whether it took effect now.
    pub fn select(
        &mut self,
        desc: &GearboxDesc,
        request: PendingShift,
        forward_speed: Fixed,
    ) -> bool {
        self.pending = PendingShift::None;
        if Self::is_against(desc, request, forward_speed) {
            self.pending = request;
            return false;
        }
        match request {
            PendingShift::None => false,
            PendingShift::Park => {
                let changed = self.shift_to(desc, 0) || !self.parked;
                self.parked = true;
                changed
            }
            PendingShift::Gear(g) => self.shift_to(desc, g),
        }
    }

    /// Takes a waiting change once the speed allows it.
    pub fn take_pending(&mut self, desc: &GearboxDesc, forward_speed: Fixed) -> bool {
        let pending = self.pending;
        if pending == PendingShift::None || Self::is_against(desc, pending, forward_speed) {
            return false;
        }
        self.select(desc, pending, forward_speed)
    }

    /// The driver shifts by hand in an automatic: one gear up or down (`step` ±1) within
    /// the forward gears, after which the automatic waits `manual_hold`.
    pub fn manual_step(&mut self, desc: &GearboxDesc, step: i32) -> bool {
        if self.selected < 1 || self.parked {
            return false;
        }
        let target = (self.selected + step).clamp(1, desc.top_gear());
        self.hold = desc.manual_hold.max(Fixed::ZERO);
        self.shift_to(desc, target)
    }

    /// Brake-to-reverse timing: true once the brake has been held at a standstill for
    /// `reverse_delay` (the timer restarts whenever `holding` is false).
    pub fn reverse_hold(&mut self, desc: &GearboxDesc, holding: bool, dt: Fixed) -> bool {
        if holding {
            self.reverse_timer += dt;
        } else {
            self.reverse_timer = Fixed::ZERO;
        }
        holding && self.reverse_timer >= desc.reverse_delay
    }

    /// Advances the shift in progress by `dt` seconds.
    pub fn advance(&mut self, dt: Fixed) {
        self.cooldown = (self.cooldown - dt).max(Fixed::ZERO);
        self.hold = (self.hold - dt).max(Fixed::ZERO);
        if self.timer > Fixed::ZERO {
            self.timer = (self.timer - dt).max(Fixed::ZERO);
            if self.timer == Fixed::ZERO {
                self.engaged = self.selected;
            }
        }
    }

    /// Automatic shifting from the gearbox output speed (rad/s; read from road speed, so
    /// wheelspin or a locked wheel does not fool it) and the throttle. Shifts up past the
    /// up-shift speed whatever the throttle (straight to the gear that fits, skipping gears
    /// when the speed jumped), kicks down at full throttle, shifts down below the down-shift
    /// speed. Only forward gears are touched; nothing happens while the driver holds a gear.
    /// Returns whether a shift started.
    pub fn automatic(&mut self, desc: &GearboxDesc, output_speed: Fixed, throttle: Fixed) -> bool {
        if self.parked
            || self.is_shifting()
            || self.cooldown > Fixed::ZERO
            || self.hold > Fixed::ZERO
            || self.selected < 1
        {
            return false;
        }
        let rpm = |g: i32| desc.rpm_in(g, output_speed);
        let t = throttle.clamp(Fixed::ZERO, Fixed::ONE);
        let up = |g: i32| desc.light_shift_up_rpm.lerp(desc.up_rpm(g), t);
        let down = |g: i32| desc.light_shift_down_rpm.lerp(desc.down_rpm(g), t);
        let nine_tenths = Fixed::from_ratio(9, 10);
        let current = self.selected;
        let top = desc.top_gear();
        if current < top && rpm(current) > up(current) {
            let mut target = current + 1;
            while target < top && rpm(target) > up(target) * nine_tenths {
                target += 1;
            }
            return self.shift_to(desc, target);
        }
        if current > 1 && throttle >= desc.kickdown_throttle && rpm(current - 1) < desc.kickdown_rpm
        {
            let mut target = current - 1;
            while target > 1 && rpm(target - 1) < desc.kickdown_rpm {
                target -= 1;
            }
            return self.shift_to(desc, target);
        }
        if current > 1 && rpm(current) < down(current) {
            let mut target = current - 1;
            while target > 1
                && rpm(target) < down(target)
                && rpm(target - 1) < up(target - 1) * nine_tenths
            {
                target -= 1;
            }
            if rpm(target) < up(target) * nine_tenths {
                return self.shift_to(desc, target);
            }
        }
        false
    }

    /// Folds the state into a digest.
    pub fn digest(&self, d: &mut Digest) {
        d.write_i32(self.engaged);
        d.write_i32(self.selected);
        d.write_fixed(self.timer);
        d.write_fixed(self.cooldown);
        d.write_fixed(self.hold);
        d.write_bool(self.parked);
        match self.pending {
            PendingShift::None => d.write_u8(0),
            PendingShift::Gear(g) => {
                d.write_u8(1);
                d.write_i32(g);
            }
            PendingShift::Park => d.write_u8(2),
        }
        d.write_fixed(self.reverse_timer);
    }
}

/// A limited-slip differential of the clutch-pack kind: the torque it can hold across its
/// outputs is a preload plus a share of the torque passing through it, plus a viscous part.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LimitedSlip {
    /// Locking torque with no torque passing, N·m.
    pub preload: Fixed,
    /// Locking torque per unit of input torque while driving (0..=1; 1 is fully locked).
    pub power_locking: Fixed,
    /// Locking torque per unit of input torque while coasting (engine braking).
    pub coast_locking: Fixed,
    /// Locking torque per rad/s of speed difference across the outputs, N·m·s.
    pub viscous: Fixed,
}

impl LimitedSlip {
    /// Locking torque (N·m) with `input_torque` N·m passing (positive: driving) and the
    /// outputs turning `speed_difference` rad/s apart.
    #[must_use]
    pub fn locking_torque(&self, input_torque: Fixed, speed_difference: Fixed) -> Fixed {
        let share = if input_torque >= Fixed::ZERO {
            self.power_locking
        } else {
            self.coast_locking
        };
        self.preload
            + share.clamp(Fixed::ZERO, Fixed::ONE) * input_torque.abs()
            + self.viscous * speed_difference.abs()
    }
}

/// How a differential shares speed between its two outputs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DifferentialKind {
    /// Equal torque to both sides, any speed difference.
    #[default]
    Open,
    /// Both sides turn together.
    Locked,
    /// Open until the locking torque is reached.
    LimitedSlip(LimitedSlip),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpm_conversion_round_trips() {
        let rpm = rad_to_rpm(Fixed::from_int(100));
        assert!((rpm - Fixed::from_ratio(954_930, 1000)).abs() < Fixed::from_ratio(1, 10));
        assert!((rpm_to_rad(rpm) - Fixed::from_int(100)).abs() < Fixed::from_ratio(1, 1000));
    }

    #[test]
    fn torque_curve_interpolates_and_holds() {
        let e = EngineDesc::default();
        assert_eq!(e.max_torque(Fixed::from_int(4500)), Fixed::from_int(250));
        assert_eq!(e.max_torque(Fixed::from_int(9000)), Fixed::from_int(200));
        let mid = e.max_torque(Fixed::from_int(3500));
        assert_eq!(mid, Fixed::from_ratio(475, 2));
        assert!(e.torque(Fixed::from_int(3000), Fixed::ZERO) < Fixed::ZERO);
    }

    #[test]
    fn governor_and_limiter() {
        let desc = EngineDesc::default();
        let dt = Fixed::from_ratio(1, 64);
        let mut e = Engine::idling(&desc);
        e.angular_velocity = rpm_to_rad(Fixed::from_int(600));
        assert!(e.effective_throttle(&desc, Fixed::ZERO, dt) > Fixed::ZERO);
        e.angular_velocity = rpm_to_rad(Fixed::from_int(7100));
        assert_eq!(e.effective_throttle(&desc, Fixed::ONE, dt), Fixed::ZERO);
        e.angular_velocity = rpm_to_rad(Fixed::from_int(6900));
        assert_eq!(e.effective_throttle(&desc, Fixed::ONE, dt), Fixed::ZERO);
        e.angular_velocity = rpm_to_rad(Fixed::from_int(6500));
        assert_eq!(e.effective_throttle(&desc, Fixed::ONE, dt), Fixed::ONE);
    }

    #[test]
    fn gearbox_shift_takes_its_time() {
        let desc = GearboxDesc::default();
        let mut g = Gearbox::in_gear(1);
        let out = rpm_to_rad(Fixed::from_int(6500)).div_or_zero(desc.ratio(1));
        assert!(g.automatic(&desc, out, Fixed::ONE));
        assert_eq!(g.gear(), 2);
        assert!(g.is_shifting());
        assert_eq!(g.ratio(&desc), Fixed::ZERO);
        g.advance(desc.shift_time);
        assert!(!g.is_shifting());
        assert_eq!(g.ratio(&desc), desc.ratios[1] * desc.final_drive);
        // Cooldown blocks an immediate second shift.
        assert!(!g.automatic(&desc, out, Fixed::ONE));
        assert!(desc.ratio(-1) < Fixed::ZERO);
    }

    #[test]
    fn automatic_skips_kicks_down_and_honours_per_gear_points() {
        let mut desc = GearboxDesc::default();
        // 40 m/s on 0.33 m wheels from first gear: straight to the gear that fits.
        let fast = Fixed::from_int(40).div_or_zero(Fixed::from_ratio(33, 100));
        let mut g = Gearbox::in_gear(1);
        assert!(g.automatic(&desc, fast, Fixed::ONE));
        assert_eq!(g.gear(), desc.drive_gear(fast));
        assert!(g.gear() >= 4);
        // Full throttle at 3000 rpm in fourth kicks down.
        let mut g = Gearbox::in_gear(4);
        let out = rpm_to_rad(Fixed::from_int(3000)).div_or_zero(desc.ratio(4));
        assert!(g.automatic(&desc, out, Fixed::ONE));
        assert!(g.gear() < 4);
        assert!(desc.rpm_in(g.gear(), out) < desc.kickdown_rpm);
        // A per-gear up-shift speed for first gear.
        desc.shift_points = vec![(Fixed::from_int(4000), Fixed::from_int(1000))];
        let mut g = Gearbox::in_gear(1);
        let out = rpm_to_rad(Fixed::from_int(4500)).div_or_zero(desc.ratio(1));
        assert!(g.automatic(&desc, out, Fixed::ONE));
        assert_eq!(g.gear(), 2);
    }

    #[test]
    fn direction_changes_wait_for_the_lockout_speed() {
        let desc = GearboxDesc::default();
        let mut g = Gearbox::in_gear(3);
        assert!(!g.select(&desc, PendingShift::Gear(-1), Fixed::from_int(20)));
        assert_eq!(g.gear(), 3);
        assert_eq!(g.pending(), PendingShift::Gear(-1));
        assert!(!g.take_pending(&desc, Fixed::from_int(5)));
        assert!(g.take_pending(&desc, Fixed::ONE));
        assert_eq!(g.gear(), -1);
        assert!(g.select(&desc, PendingShift::Park, Fixed::ZERO));
        assert!(g.is_parked());
        assert_eq!(g.ratio(&desc), Fixed::ZERO);
        assert!(g.select(&desc, PendingShift::Gear(1), Fixed::ZERO));
        assert!(!g.is_parked());
    }

    #[test]
    fn idle_and_coast_fallbacks() {
        let mut engine = EngineDesc {
            torque_curve: vec![(Fixed::ONE, Fixed::ONE), (Fixed::TWO, Fixed::TWO)],
            ..Default::default()
        };
        assert_eq!(engine.max_torque(Fixed::ZERO), Fixed::ONE);
        assert_eq!(engine.peak_torque(), Fixed::TWO);
        let mut idling = Engine::idling(&engine);
        assert_eq!(
            idling.effective_throttle(&engine, Fixed::HALF, Fixed::ZERO),
            Fixed::HALF
        );
        engine.torque_curve.clear();
        assert_eq!(engine.max_torque(Fixed::ONE), Fixed::ZERO);
        assert_eq!(engine.peak_torque(), Fixed::ZERO);
        let c = ClutchDesc {
            engage_rpm: Fixed::ONE,
            anti_stall: false,
            ..Default::default()
        };
        assert_eq!(c.automatic_engagement(Fixed::ONE, Fixed::ONE), Fixed::ZERO);
        assert_eq!(c.automatic_engagement(Fixed::TWO, Fixed::ONE), Fixed::ONE);
        assert_eq!(
            c.anti_stall_factor(Fixed::ZERO, Fixed::ONE, Fixed::TWO),
            Fixed::ONE
        );
        let lsd = LimitedSlip {
            power_locking: Fixed::ONE,
            coast_locking: Fixed::HALF,
            preload: Fixed::ZERO,
            viscous: Fixed::ZERO,
        };
        assert_eq!(lsd.locking_torque(-Fixed::TWO, Fixed::ZERO), Fixed::ONE);
    }

    #[test]
    fn immediate_shifts_and_queued_directions() {
        let g = GearboxDesc {
            shift_time: Fixed::ZERO,
            ..Default::default()
        };
        let mut box_ = Gearbox::in_gear(0);
        assert!(!box_.manual_step(&g, 1));
        assert!(!box_.shift_to(&g, -2));
        assert!(box_.shift_to(&g, 1));
        assert!(box_.shift_to(&g, 2));
        assert_eq!(box_.ratio(&g), g.ratio(2));
        assert!(!Gearbox::is_against(&g, PendingShift::None, Fixed::TWO));
        assert!(!box_.select(&g, PendingShift::None, Fixed::TWO));
        let mut hashes = std::collections::BTreeSet::new();
        for pending in [
            PendingShift::None,
            PendingShift::Gear(-1),
            PendingShift::Park,
        ] {
            let mut gearbox = Gearbox::in_gear(1);
            gearbox.select(&g, pending, Fixed::from_int(20));
            let mut d = Digest::new();
            gearbox.digest(&mut d);
            assert!(hashes.insert(d.finish()));
        }
        let wide = GearboxDesc {
            ratios: vec![Fixed::from_int(100), Fixed::ONE],
            ..g
        };
        let mut second = Gearbox::in_gear(2);
        assert!(!second.automatic(&wide, Fixed::from_int(5), Fixed::ZERO));
        assert_eq!(second.gear(), 2);
    }
}
