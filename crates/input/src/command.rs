//! The per-tick command: a player's actions, quantised and packed.
//!
//! A fixed-step simulation should not read devices. It reads one small
//! value per player per tick, and that value is all of the player's
//! input the simulation ever sees — which makes it the thing to record
//! for a replay and the thing to send in a lockstep session. Because it
//! is built from integers by integer arithmetic, the same devices doing
//! the same thing produce the same bytes on every machine.

use crate::q16::{self, ONE};
use crate::system::{ActionId, Input, PlayerId};

/// One player's input for one tick, as plain data.
///
/// Twenty-four bytes. What each bit and each axis means is decided by a
/// [`CommandLayout`], which both ends of a session build the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct InputCommand {
    /// The tick this is the input for.
    pub tick: u32,
    /// One bit per button action: on for the tick it fires and while the
    /// hold that firing began lasts; on for just the tick of a firing
    /// that is never held (a tap, a release). A control already down
    /// when its map was enabled sets no bit until it is pressed again —
    /// the same rule [`Input::pressed`] follows. An action with a
    /// `Repeat` binding is on for exactly the ticks it fires (the first
    /// press and each repeat), so for it [`CommandLayout::held`] reads
    /// "fired on this tick"; give it an interval longer than a tick and
    /// [`CommandLayout::pressed`] sees each repeat as well.
    pub buttons: u32,
    /// Axis values, each scaled so its layout range maps to ±32767.
    /// -32768 never appears in a command made or read by this crate.
    ///
    /// Each component is quantised on its own, so a two-dimensional value
    /// read from a command a peer sent can be up to √2 long even where
    /// the sender clamps its length to one: a simulation that relies on a
    /// bound length must clamp the vector itself.
    pub axes: [i16; InputCommand::AXES],
}

impl InputCommand {
    /// How many axis slots a command has.
    pub const AXES: usize = 8;
    /// How many button bits a command has.
    pub const BUTTONS: usize = 32;
    /// The size of the packed form.
    pub const BYTES: usize = 24;

    /// The packed form: tick, buttons, then the axes, all little-endian.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; Self::BYTES] {
        let mut bytes = [0u8; Self::BYTES];
        let (head, axes) = bytes.split_at_mut(8);
        let (tick, buttons) = head.split_at_mut(4);
        tick.copy_from_slice(&self.tick.to_le_bytes());
        buttons.copy_from_slice(&self.buttons.to_le_bytes());
        for (slot, axis) in axes.as_chunks_mut::<2>().0.iter_mut().zip(self.axes) {
            slot.copy_from_slice(&axis.to_le_bytes());
        }
        bytes
    }

    /// Read the packed form back. Every bit pattern is a valid command;
    /// an axis of -32768 reads as -32767, the most a command holds.
    #[must_use]
    pub fn from_bytes(bytes: &[u8; Self::BYTES]) -> Self {
        let [t0, t1, t2, t3, b0, b1, b2, b3, rest @ ..] = *bytes;
        let mut axes = [0i16; Self::AXES];
        for (axis, pair) in axes.iter_mut().zip(rest.as_chunks::<2>().0) {
            *axis = i16::from_le_bytes(*pair).max(-32_767);
        }
        Self {
            tick: u32::from_le_bytes([t0, t1, t2, t3]),
            buttons: u32::from_le_bytes([b0, b1, b2, b3]),
            axes,
        }
    }
}

/// One axis slot of a layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AxisSlot {
    action: ActionId,
    /// Which component of the action's value.
    component: usize,
    /// The value that maps to full scale, Q16.16.
    range: i32,
    /// Whether the slot is kept to eight bits of precision.
    coarse: bool,
}

/// Which action goes in which bit and which axis slot of a command.
///
/// Built once, the same way on every machine that will exchange
/// commands:
///
/// ```
/// # use renew_input::{ActionKind, CommandLayout, Input, PlayerId};
/// # let mut input = Input::new();
/// # let map = input.add_map("gameplay", 0);
/// # let jump = input.add_action(map, "jump", ActionKind::Button);
/// # let steer = input.add_action(map, "move", ActionKind::Axis2);
/// let layout = CommandLayout::new().button(jump).axis2(steer);
/// let command = input.command(PlayerId(0), &layout, 0);
/// assert!(!layout.held(&command, jump));
/// assert_eq!(layout.axis2_value(&command, steer), [0, 0]);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommandLayout {
    buttons: Vec<ActionId>,
    axes: Vec<AxisSlot>,
    dropped: usize,
    /// How many axis slots the last field added took.
    last_added: usize,
}

impl CommandLayout {
    /// An empty layout.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            buttons: Vec::new(),
            axes: Vec::new(),
            dropped: 0,
            last_added: 0,
        }
    }

    /// Give `action` the next button bit. A layout has 32; one more is
    /// left out and counted by [`dropped`](Self::dropped), and a debug
    /// build stops there, since a field that silently goes missing is a
    /// mistake in the game's code.
    #[must_use]
    pub fn button(mut self, action: ActionId) -> Self {
        self.last_added = 0;
        if self.buttons.len() < InputCommand::BUTTONS {
            self.buttons.push(action);
        } else {
            self.dropped += 1;
            debug_assert!(
                self.dropped == 0,
                "a command layout holds at most {} buttons",
                InputCommand::BUTTONS
            );
        }
        self
    }

    /// Give `action`'s value the next axis slot, with one as full scale:
    /// right for a stick, a trigger, or keys.
    #[must_use]
    pub fn axis(self, action: ActionId) -> Self {
        self.axis_ranged(action, ONE)
    }

    /// Give `action`'s value the next axis slot, with `range` (Q16.16)
    /// as full scale. For values that are not within one, such as
    /// pointer motion: choose the largest movement worth keeping, and
    /// everything beyond it is clamped.
    #[must_use]
    pub fn axis_ranged(mut self, action: ActionId, range: i32) -> Self {
        self.last_added = 0;
        self.push_axis(action, 0, range);
        self
    }

    /// Give both components of `action`'s value the next two axis slots,
    /// with one as full scale.
    #[must_use]
    pub fn axis2(self, action: ActionId) -> Self {
        self.axis2_ranged(action, ONE)
    }

    /// Give both components of `action`'s value the next two axis slots,
    /// with `range` (Q16.16) as full scale.
    #[must_use]
    pub fn axis2_ranged(mut self, action: ActionId, range: i32) -> Self {
        self.last_added = 0;
        self.push_axis(action, 0, range);
        self.push_axis(action, 1, range);
        self
    }

    /// Keep the axis field just added to eight bits of precision instead
    /// of sixteen — 127 steps each way, which is plenty for a movement
    /// stick and halves what it costs in [`pack`](Self::pack).
    ///
    /// The command itself carries the coarse value, so the machine that
    /// produced it and a machine that unpacked it read the same number.
    #[must_use]
    pub fn coarse(mut self) -> Self {
        for slot in self.axes.iter_mut().rev().take(self.last_added) {
            slot.coarse = true;
        }
        self
    }

    fn push_axis(&mut self, action: ActionId, component: usize, range: i32) {
        if self.axes.len() < InputCommand::AXES {
            self.axes.push(AxisSlot {
                action,
                component,
                range: range.max(1),
                coarse: false,
            });
            self.last_added += 1;
        } else {
            self.dropped += 1;
            debug_assert!(
                self.dropped == 0,
                "a command layout holds at most {} axis slots",
                InputCommand::AXES
            );
        }
    }

    /// How many fields did not fit and were left out. A layout is right
    /// when this is nought; check it once where the layout is built.
    #[must_use]
    pub const fn dropped(&self) -> usize {
        self.dropped
    }

    fn bit(&self, action: ActionId) -> Option<u32> {
        let position = self.buttons.iter().position(|known| *known == action)?;
        Some(1 << position)
    }

    fn slot(&self, action: ActionId, component: usize) -> Option<(usize, i32)> {
        self.axes
            .iter()
            .position(|slot| slot.action == action && slot.component == component)
            .and_then(|at| self.axes.get(at).map(|slot| (at, slot.range)))
    }

    /// Whether `action`'s bit is set in `command`.
    #[must_use]
    pub fn held(&self, command: &InputCommand, action: ActionId) -> bool {
        self.bit(action)
            .is_some_and(|bit| command.buttons & bit != 0)
    }

    /// Whether `action`'s bit is set in `command` and was not in the
    /// tick before: the press edge, as a simulation derives it.
    #[must_use]
    pub fn pressed(&self, command: &InputCommand, before: &InputCommand, action: ActionId) -> bool {
        self.held(command, action) && !self.held(before, action)
    }

    fn component(&self, command: &InputCommand, action: ActionId, component: usize) -> i32 {
        let Some((at, range)) = self.slot(action, component) else {
            return 0;
        };
        let stored = command.axes.get(at).copied().unwrap_or(0);
        q16::saturate(i64::from(stored) * i64::from(range) / 32_767)
    }

    /// `action`'s value from `command`, Q16.16, as exactly the value a
    /// simulation on any machine reads from the same command.
    #[must_use]
    pub fn axis_value(&self, command: &InputCommand, action: ActionId) -> i32 {
        self.component(command, action, 0)
    }

    /// `action`'s vector from `command`, Q16.16.
    #[must_use]
    pub fn axis2_value(&self, command: &InputCommand, action: ActionId) -> [i32; 2] {
        [
            self.component(command, action, 0),
            self.component(command, action, 1),
        ]
    }

    /// How many bytes [`pack`](Self::pack) writes for this layout: one
    /// per eight buttons, two per axis slot, one per coarse axis slot.
    #[must_use]
    pub fn packed_len(&self) -> usize {
        let axes: usize = self
            .axes
            .iter()
            .map(|slot| if slot.coarse { 1 } else { 2 })
            .sum();
        self.buttons.len().div_ceil(8) + axes
    }

    /// Append the smallest form of `command` to `out`: only the button
    /// bits and axis slots this layout uses, little-endian. The tick is
    /// not written — whatever frames the bytes knows it.
    ///
    /// This is the form to send or to store per tick; a movement vector,
    /// a few buttons and an aim angle come to a handful of bytes.
    pub fn pack(&self, command: &InputCommand, out: &mut Vec<u8>) {
        let buttons = command.buttons.to_le_bytes();
        out.extend(buttons.iter().take(self.buttons.len().div_ceil(8)));
        for (slot, value) in self.axes.iter().zip(command.axes) {
            if slot.coarse {
                out.extend(coarsen(value).to_le_bytes());
            } else {
                out.extend(value.to_le_bytes());
            }
        }
    }

    /// Read back what [`pack`](Self::pack) wrote, as the command for
    /// `tick`. `None` unless `bytes` is exactly
    /// [`packed_len`](Self::packed_len) long. Any content is accepted:
    /// button bits the layout does not use are cleared, and every axis
    /// value is one a command can hold.
    #[must_use]
    pub fn unpack(&self, bytes: &[u8], tick: u32) -> Option<InputCommand> {
        let (buttons, mut rest) = bytes.split_at_checked(self.buttons.len().div_ceil(8))?;
        let mut word = [0u8; 4];
        for (to, from) in word.iter_mut().zip(buttons) {
            *to = *from;
        }
        let used = u32::try_from((1u64 << self.buttons.len()) - 1).unwrap_or(u32::MAX);
        let mut command = InputCommand {
            tick,
            buttons: u32::from_le_bytes(word) & used,
            ..InputCommand::default()
        };
        for (slot, axis) in self.axes.iter().zip(command.axes.iter_mut()) {
            if slot.coarse {
                let (first, tail) = rest.split_first()?;
                *axis = refine(i8::from_le_bytes([*first]));
                rest = tail;
            } else {
                let (pair, tail) = rest.split_first_chunk::<2>()?;
                *axis = i16::from_le_bytes(*pair).max(-32_767);
                rest = tail;
            }
        }
        rest.is_empty().then_some(command)
    }
}

/// A sixteen-bit axis value as its nearest eight-bit one, ±127.
fn coarsen(value: i16) -> i8 {
    let scaled = i32::from(value) * 127;
    let half = if scaled < 0 { -16_383 } else { 16_383 };
    i8::try_from(((scaled + half) / 32_767).clamp(-127, 127)).unwrap_or(0)
}

/// An eight-bit axis value on the sixteen-bit scale. [`coarsen`] of the
/// result is the value given, so the pair is a stable round trip.
fn refine(value: i8) -> i16 {
    i16::try_from(i32::from(value.max(-127)) * 32_767 / 127).unwrap_or(0)
}

/// `value` as a signed 16-bit fraction of `range`, rounded to nearest.
fn quantise(value: i32, range: i32) -> i16 {
    let scaled = i64::from(value) * 32_767;
    let range = i64::from(range.max(1));
    let half = if scaled < 0 { -range / 2 } else { range / 2 };
    let steps = ((scaled + half) / range).clamp(-32_767, 32_767);
    i16::try_from(steps).unwrap_or(0)
}

impl Input {
    /// A player's input for this tick, quantised and laid out by
    /// `layout`. Call after [`update`](Self::update).
    #[must_use]
    pub fn command(&self, player: PlayerId, layout: &CommandLayout, tick: u32) -> InputCommand {
        let mut command = InputCommand {
            tick,
            ..InputCommand::default()
        };
        for (action, position) in layout.buttons.iter().zip(0u32..) {
            if self.command_on(player, *action) {
                command.buttons |= 1 << position;
            }
        }
        for (slot, axis) in layout.axes.iter().zip(command.axes.iter_mut()) {
            let value = self.reading(player, slot.action).value;
            let fine = quantise(value.get(slot.component).copied().unwrap_or(0), slot.range);
            *axis = if slot.coarse {
                refine(coarsen(fine))
            } else {
                fine
            };
        }
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_survives_its_bytes() {
        let command = InputCommand {
            tick: 0x0102_0304,
            buttons: 0x8000_0005,
            axes: [1, -1, 32_767, -32_767, 0, 12_345, -2, 77],
        };
        let bytes = command.to_bytes();
        assert_eq!(&bytes[..8], &[4, 3, 2, 1, 5, 0, 0, 0x80]);
        assert_eq!(InputCommand::from_bytes(&bytes), command);
    }

    #[test]
    fn coarse_axes_round_trip_exactly_at_every_step() {
        for step in -127i8..=127 {
            assert_eq!(coarsen(refine(step)), step);
        }
        assert_eq!(refine(127), 32_767);
        assert_eq!(refine(-127), -32_767);
        assert_eq!(refine(-128), -32_767);
        assert_eq!(coarsen(i16::MIN), -127);
        assert_eq!(coarsen(200), 1);
        assert_eq!(coarsen(100), 0);
    }

    #[test]
    fn quantising_is_symmetric_and_clamped() {
        assert_eq!(quantise(ONE, ONE), 32_767);
        assert_eq!(quantise(-ONE, ONE), -32_767);
        assert_eq!(quantise(ONE / 2, ONE), 16_384);
        assert_eq!(quantise(-ONE / 2, ONE), -16_384);
        assert_eq!(quantise(5 * ONE, ONE), 32_767);
        assert_eq!(quantise(100 * ONE, 400 * ONE), 8_192);
        assert_eq!(quantise(0, ONE), 0);
    }

    #[test]
    fn an_action_outside_the_layout_reads_as_nought() {
        let mut input = crate::system::Input::new();
        let map = input.add_map("m", 0);
        let inside = input.add_action(map, "inside", crate::ActionKind::Axis1);
        let outside = input.add_action(map, "outside", crate::ActionKind::Axis1);
        let layout = CommandLayout::new().axis(inside);
        let command = InputCommand {
            tick: 0,
            buttons: 0,
            axes: [32_767, 0, 0, 0, 0, 0, 0, 0],
        };
        assert_eq!(layout.axis_value(&command, inside), ONE);
        assert_eq!(layout.axis_value(&command, outside), 0);
        assert_eq!(layout.axis2_value(&command, outside), [0, 0]);
        assert!(!layout.held(&command, outside));
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "holds at most 32 buttons")]
    fn a_thirty_third_button_is_a_mistake_a_debug_build_stops_at() {
        let mut layout = CommandLayout::new();
        for _ in 0..=InputCommand::BUTTONS {
            layout = layout.button(crate::system::ActionId(0));
        }
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "holds at most 8 axis slots")]
    fn a_ninth_axis_slot_is_a_mistake_a_debug_build_stops_at() {
        let mut layout = CommandLayout::new();
        for _ in 0..=InputCommand::AXES {
            layout = layout.axis(crate::system::ActionId(0));
        }
    }
}
