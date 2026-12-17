//! The action layer: maps of actions, the players who read them, and the
//! tick that turns device state into action state.

use renew_event::{GamepadEvent, GamepadId, RumbleRequest, WindowEvent};

use crate::bind::{Bind, Part, Source};
use crate::control::{Control, ControlDevice};
use crate::device::{DeviceKind, Devices, PAD_COUNT, Raw};
use crate::digest::{Digest, Fnv};
use crate::interact::{InteractState, Interaction, Outcome};
use crate::process::{self, Processor};
use crate::q16::{self, HALF, ONE};
use crate::rebind::Listening;
use crate::rumble::{RumbleEffect, RumbleState};

/// A map of actions: a context such as gameplay, a vehicle, or a menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MapId(pub(crate) u16);

/// One action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ActionId(pub(crate) u16);

/// One player. Player 0 always exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PlayerId(pub u8);

/// One binding of one action, by position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BindingRef {
    /// The action it belongs to.
    pub action: ActionId,
    /// Its position among that action's bindings, in the order bound.
    pub index: u16,
}

/// What shape of value an action has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActionKind {
    /// On or off.
    Button,
    /// One number.
    Axis1,
    /// A two-dimensional vector.
    Axis2,
}

/// What a map does to the maps below it while it is enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum MapConsume {
    /// Nothing: lower maps see everything too.
    None,
    /// Every control this map has a binding for is hidden from lower
    /// maps — whether or not it is being pressed, so a lower map cannot
    /// react to a key this one merely *could* use. A chord's controls
    /// are the exception: they are hidden only while its modifiers are
    /// down, so a lower map's plain S still works beside this map's
    /// Ctrl+S. Hiding is per control, and an axis hides its halves.
    #[default]
    Bound,
    /// Lower maps see no input at all: a modal screen.
    All,
}

/// What an action is doing this tick, for one player.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ActionReading {
    /// The value, Q16.16. A button is nought or one in the first
    /// component; a one-dimensional axis uses the first component only.
    pub value: [i32; 2],
    /// The action is on: its control is down, or its timed pattern has
    /// completed and is still being held.
    pub held: bool,
    /// The action fired on this tick.
    pub fired: bool,
    /// The action stopped being held on this tick.
    pub released: bool,
    /// How long it has been held, in microseconds of tick time.
    pub held_micros: u64,
    /// How far along a timed pattern is, Q16.16 from nought to one —
    /// what a "hold to confirm" ring draws.
    pub progress: i32,
}

/// Something the layer wants the game to know, valid for one tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// A player started using a different device: switch the button
    /// prompts.
    DeviceChanged {
        /// Who.
        player: PlayerId,
        /// What they are holding now.
        device: DeviceKind,
    },
    /// A rebinding that was listening has bound a control.
    Rebound {
        /// The binding changed.
        binding: BindingRef,
        /// The part of it changed.
        part: Part,
        /// The control now in it.
        control: Control,
        /// How many other bindings used that control already.
        conflicts: u16,
    },
    /// A rebinding heard a control and did not bind it, because other
    /// bindings already use it and the policy was to refuse.
    RebindRefused {
        /// The binding that was being changed.
        binding: BindingRef,
        /// The part of it.
        part: Part,
        /// The control that was heard.
        control: Control,
        /// How many other bindings use that control.
        conflicts: u16,
    },
    /// A controller one of the player's devices relied on was
    /// disconnected: everything on it has been released, and rumble for
    /// it stops. Prompt the player to reconnect or pick another device.
    DeviceLost {
        /// Who.
        player: PlayerId,
        /// The controller that went away.
        pad: GamepadId,
    },
    /// A rebinding stopped without binding anything: cancelled or timed
    /// out.
    RebindCancelled {
        /// The binding that was being changed.
        binding: BindingRef,
        /// The part of it.
        part: Part,
    },
}

pub(crate) struct Map {
    pub(crate) name: String,
    priority: i32,
    consume: MapConsume,
    pub(crate) actions: Vec<ActionId>,
}

/// One binding as stored: what it is now and what it was bound as.
pub(crate) struct Slot {
    pub(crate) bind: Bind,
    pub(crate) default_source: Source,
    pub(crate) default_modifiers: [Option<Control>; 2],
}

pub(crate) struct Action {
    pub(crate) name: String,
    pub(crate) map: MapId,
    kind: ActionKind,
    pub(crate) bindings: Vec<Slot>,
    processors: Vec<Processor>,
    buffer_micros: u64,
}

#[derive(Default, Clone)]
struct BindingRun {
    interact: InteractState,
    memory: [i32; 2],
    /// The binding could not read its controls on the last tick: its map
    /// was not listening, or something above it had taken them.
    was_blocked: bool,
    /// The binding's controls were already down when it became able to
    /// read them. Until they are let go their state counts and their
    /// edges do not.
    stale: bool,
    /// Which of the source's controls (bit = position in
    /// [`Source::controls`]) were hidden on the last tick by a map above
    /// or a larger chord. One that comes back into view while down makes
    /// the binding stale, as a whole binding coming back does.
    hidden: u8,
}

#[derive(Default, Clone)]
struct ActionRun {
    reading: ActionReading,
    memory: [i32; 2],
    /// Whether any plain-press binding was down last tick.
    press_down: bool,
    /// How much longer the last firing stays buffered.
    buffer_left: u64,
    /// Whether this tick's firing has been taken.
    taken: bool,
    /// Whether the action's current hold began with a firing. A hold
    /// that began without one (a control already down when its map was
    /// enabled) is state, not a press, and the per-tick command leaves
    /// it out.
    armed: bool,
    bindings: Vec<BindingRun>,
}

struct Player {
    devices: Devices,
    last_device: DeviceKind,
    map_enabled: Vec<bool>,
    /// The binding groups this player reads, one bit each.
    groups: u32,
    actions: Vec<ActionRun>,
    /// The first control that went down on this player's devices in the
    /// last tick.
    any_hit: Option<Control>,
    rumble: RumbleState,
}

/// The device a player with these devices starts out holding.
const fn first_device(devices: Devices) -> DeviceKind {
    match devices {
        Devices::Pad(pad) => DeviceKind::Pad(pad),
        _ => DeviceKind::KeyboardMouse,
    }
}

/// The action layer.
///
/// Declare maps, actions and bindings once; feed it events as they
/// arrive; call [`Input::update`] once per tick with the tick's duration;
/// then read. See the crate documentation for a walk through.
pub struct Input {
    pub(crate) maps: Vec<Map>,
    pub(crate) actions: Vec<Action>,
    players: Vec<Player>,
    pub(crate) raw: Raw,
    /// Map indices from highest priority to lowest.
    order: Vec<u16>,
    pub(crate) notices: Vec<Notice>,
    join: Option<Devices>,
    pub(crate) listening: Option<Listening>,
    /// Controls hidden from the maps still to be evaluated this tick.
    consumed: Vec<Control>,
    /// Controls in use by a chord this tick, with the chord's size.
    shadowed: Vec<(Control, usize)>,
    rumble_out: Vec<RumbleRequest>,
    /// Controllers disconnected since the last tick, one bit each.
    lost: u8,
}

impl core::fmt::Debug for Input {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Input")
            .field("maps", &self.maps.len())
            .field("actions", &self.actions.len())
            .field("players", &self.players.len())
            .finish_non_exhaustive()
    }
}

impl Default for Input {
    fn default() -> Self {
        Self::new()
    }
}

fn index_u16(length: usize) -> u16 {
    u16::try_from(length).unwrap_or(u16::MAX)
}

/// Which halves of a control another control hides: `(positive,
/// negative)`.
fn hidden_halves(control: Control, by: Control) -> (bool, bool) {
    if !control.overlaps(by) {
        return (false, false);
    }
    match (control, by) {
        (Control::Axis(_), Control::AxisPositive(_)) | (Control::WheelY, Control::WheelUp) => {
            (true, false)
        }
        (Control::Axis(_), Control::AxisNegative(_)) | (Control::WheelY, Control::WheelDown) => {
            (false, true)
        }
        _ => (true, true),
    }
}

/// What one binding can see of the devices this tick: the raw state,
/// less what maps above took and what larger chords are using.
///
/// Hiding is **per control**, not per binding: a vector bound to four
/// keys of which a higher map took two still reads the other two, and a
/// stick whose rightward half a menu took still reads leftward.
struct View<'a> {
    raw: &'a Raw,
    devices: Devices,
    consumed: &'a [Control],
    shadowed: &'a [(Control, usize)],
    /// The binding's chord size: only larger chords shadow it.
    size: usize,
}

impl View<'_> {
    fn halves(&self, control: Control) -> (bool, bool) {
        let size = self.size;
        let taken = self.consumed.iter().copied().chain(
            self.shadowed
                .iter()
                .filter(|(_, chord)| *chord > size)
                .map(|(used, _)| *used),
        );
        let mut hidden = (false, false);
        for by in taken {
            let (positive, negative) = hidden_halves(control, by);
            hidden = (hidden.0 || positive, hidden.1 || negative);
            if hidden == (true, true) {
                break;
            }
        }
        hidden
    }

    fn hidden(&self, control: Control) -> bool {
        self.halves(control) == (true, true)
    }

    fn mask(&self, control: Control, value: i32) -> i32 {
        match self.halves(control) {
            (true, true) => 0,
            (true, false) => value.min(0),
            (false, true) => value.max(0),
            (false, false) => value,
        }
    }

    fn read(&self, control: Control) -> i32 {
        self.mask(control, self.raw.value(control, self.devices))
    }

    /// A source's value from what is visible.
    fn source(&self, source: &Source) -> [i32; 2] {
        let value = |control: Control| self.read(control);
        match *source {
            Source::Control(control) => [value(control), 0],
            Source::Axis1 { negative, positive } => {
                [value(positive).saturating_sub(value(negative)), 0]
            }
            Source::Axis2 {
                up,
                down,
                left,
                right,
            } => [
                value(right).saturating_sub(value(left)),
                value(up).saturating_sub(value(down)),
            ],
            // Both components of a stick come from the same controller.
            Source::Pair {
                x: Control::Axis(ax),
                y: Control::Axis(ay),
            } => {
                let [x, y] = self.raw.pad_pair(ax, ay, self.devices);
                [
                    self.mask(Control::Axis(ax), x),
                    self.mask(Control::Axis(ay), y),
                ]
            }
            Source::Pair { x, y } => [value(x), value(y)],
        }
    }

    /// Whether nothing of the source can be seen.
    fn all_hidden(&self, source: &Source) -> bool {
        source.controls().all(|(_, control)| self.hidden(control))
    }

    /// Which of the source's controls are wholly hidden, one bit each in
    /// [`Source::controls`] order.
    fn hidden_mask(&self, source: &Source) -> u8 {
        source
            .controls()
            .zip(0u32..)
            .filter(|((_, control), _)| self.hidden(*control))
            .fold(0, |mask, (_, index)| mask | (1u8 << index))
    }
}

/// Whether a prompt on a pad (`on_pad`) or on the keyboard and mouse
/// can show `bind`: it reads something, and everything it reads is on
/// that kind of device.
fn shown_on(bind: &Bind, on_pad: bool) -> bool {
    let mut bound = bind
        .source
        .controls()
        .map(|(_, control)| control)
        .filter(|control| *control != Control::Unbound)
        .peekable();
    bound.peek().is_some()
        && bound.all(|control| (control.device() == ControlDevice::Pad) == on_pad)
}

fn modifiers_down(bind: &Bind, raw: &Raw, devices: Devices) -> bool {
    bind.modifiers
        .iter()
        .flatten()
        .all(|modifier| raw.value(*modifier, devices).saturating_abs() >= HALF)
}

/// What one player's tick looks like from inside one map.
struct Frame<'a> {
    raw: &'a Raw,
    devices: Devices,
    /// The binding groups the player reads.
    groups: u32,
    /// Whether the map is enabled and nothing above it blocks it.
    live: bool,
    consumed: &'a [Control],
    shadowed: &'a [(Control, usize)],
    dt_micros: u32,
}

/// What one binding contributed to its action this tick.
struct Contribution {
    /// The binding's value after its processors and that value's
    /// length, if the value may reach the action.
    passing: Option<([i32; 2], i32)>,
    /// A plain press that is down and was pressed while listening.
    press_down: bool,
    /// A pattern other than a plain press completed.
    fired: bool,
    held: bool,
    progress: i32,
}

/// Whether any control of `bind` was newly actuated during this tick.
fn fresh(bind: &Bind, raw: &Raw, devices: Devices) -> bool {
    bind.source
        .controls()
        .map(|(_, control)| control)
        .chain(bind.modifiers.iter().flatten().copied())
        .any(|control| raw.hit(control, devices))
}

/// Advance one binding by one tick.
fn contribute(bind: &Bind, binding: &mut BindingRun, frame: &Frame<'_>) -> Contribution {
    let Frame {
        raw,
        devices,
        groups,
        live,
        consumed,
        shadowed,
        dt_micros,
    } = *frame;
    let view = View {
        raw,
        devices,
        consumed,
        shadowed,
        size: bind.modifier_count(),
    };
    let blocked = !live || bind.groups & groups == 0 || view.all_hidden(&bind.source);
    let hidden_now = view.hidden_mask(&bind.source);
    let uncovered = binding.hidden & !hidden_now;
    binding.hidden = hidden_now;
    let input = if !blocked && modifiers_down(bind, raw, devices) {
        view.source(&bind.source)
    } else {
        [0, 0]
    };
    let value = process::run(&bind.processors, input, dt_micros, &mut binding.memory);
    let magnitude = q16::length(value[0], value[1]);
    let raw_magnitude = q16::length(input[0], input[1]);
    // A source made only of keys and buttons is down when they are,
    // whatever its processors make of the value; an analog source is
    // judged after them, so its dead zone decides.
    let digital = bind
        .source
        .controls()
        .all(|(_, control)| control.is_digital() || control == Control::Unbound);
    let judged = if digital { raw_magnitude } else { magnitude };
    // Once down, a control stays down until it has come back to three
    // quarters of the press point, so a trigger resting on the threshold
    // does not chatter.
    let press = bind.press_point.max(1);
    let threshold = if binding.interact.is_down() {
        (press - press / 4).max(1)
    } else {
        press
    };
    let down = judged >= threshold;
    // A control that was already down when the binding became able to
    // read it — its map was just enabled, the chord above it just ended —
    // was not pressed *for* this binding. Its state counts; its edges do
    // not, until it has been let go.
    //
    // "At rest" is judged on the control itself as well as on the shaped
    // value, so a smoothed value still climbing toward a held control is
    // not mistaken for a new press when it arrives.
    let resting = !down && raw_magnitude < press;
    if blocked {
        binding.was_blocked = true;
        binding.stale = false;
    } else {
        if binding.was_blocked {
            binding.was_blocked = false;
            binding.stale = !resting && !fresh(bind, raw, devices);
        } else if uncovered != 0 && !binding.interact.is_down() {
            // Part of the binding was hidden and is visible again: a
            // control of it that was already down then is state, not a
            // press, exactly as for a whole binding coming back.
            let held_on = bind
                .source
                .controls()
                .zip(0u32..)
                .any(|((_, control), index)| {
                    uncovered & (1u8 << index) != 0
                        && raw.value(control, devices).saturating_abs() >= HALF
                        && !raw.hit(control, devices)
                });
            binding.stale |= held_on && !resting;
        }
        if resting {
            binding.stale = false;
        }
    }
    let plain = bind.interaction == Interaction::Press;
    let outcome = if blocked || (binding.stale && !plain) {
        // Cancelled rather than released: a pattern cut short by its map
        // going away must not complete.
        binding.interact = InteractState::default();
        Outcome::default()
    } else {
        binding.interact.step(bind.interaction, down, dt_micros)
    };
    // An analog value passes whether or not it has reached the press
    // point; a timed pattern lets it through once it is held.
    let passes = !blocked && (plain || outcome.held);
    Contribution {
        passing: passes.then_some((value, magnitude)),
        press_down: plain && down && !binding.stale,
        fired: !plain && outcome.fired,
        held: outcome.held,
        progress: outcome.progress,
    }
}

/// Evaluate one action for one player for one tick.
fn evaluate(action: &Action, run: &mut ActionRun, frame: &Frame<'_>) {
    let dt_micros = frame.dt_micros;
    let mut value = [0i32; 2];
    let mut best = -1i32;
    let mut held = false;
    let mut fired = false;
    let mut press_down = false;
    let mut progress = 0i32;
    for (slot, binding) in action.bindings.iter().zip(run.bindings.iter_mut()) {
        let part = contribute(&slot.bind, binding, frame);
        // Plain presses fire together, on the edge of "any of them is
        // down": a second key for an action already held is not news.
        press_down |= part.press_down;
        fired |= part.fired;
        held |= part.held;
        progress = progress.max(part.progress);
        if let Some((shaped, magnitude)) = part.passing
            && magnitude > best
        {
            best = magnitude;
            value = shaped;
        }
    }
    fired |= press_down && !run.press_down;
    run.press_down = press_down;
    run.armed = fired || (held && run.armed);

    let value = process::run(&action.processors, value, dt_micros, &mut run.memory);
    let value = match action.kind {
        ActionKind::Button => [if held { ONE } else { 0 }, 0],
        ActionKind::Axis1 => [value[0], 0],
        ActionKind::Axis2 => value,
    };
    let was = run.reading;
    let held_micros = if held && was.held {
        was.held_micros.saturating_add(u64::from(dt_micros))
    } else {
        0
    };
    run.buffer_left = run.buffer_left.saturating_sub(u64::from(dt_micros));
    run.taken = false;
    if fired {
        run.buffer_left = action.buffer_micros;
    }
    run.reading = ActionReading {
        value,
        held,
        fired,
        released: was.held && !held,
        held_micros,
        progress,
    };
}

/// Note the controls of every chord in `slots` that is in use this tick,
/// with the chord's size, so smaller bindings of the same controls stand
/// aside.
fn shadow_chords<'a>(
    slots: impl Iterator<Item = &'a Slot>,
    raw: &Raw,
    player: &Player,
    consumed: &[Control],
    shadowed: &mut Vec<(Control, usize)>,
) {
    for slot in slots {
        let bind = &slot.bind;
        let size = bind.modifier_count();
        let view = View {
            raw,
            devices: player.devices,
            consumed,
            shadowed,
            size,
        };
        if size == 0
            || bind.groups & player.groups == 0
            || view.all_hidden(&bind.source)
            || !modifiers_down(bind, raw, player.devices)
        {
            continue;
        }
        let input = view.source(&bind.source);
        if q16::length(input[0], input[1]) >= bind.press_point.max(1) {
            let used = bind
                .source
                .controls()
                .filter(|(_, control)| *control != Control::Unbound)
                .map(|(_, control)| (control, size));
            shadowed.extend(used);
        }
    }
}

/// Hide from lower maps every control `slots` bind for `player`. A
/// chord's controls are taken only while its modifiers are down: Ctrl+S
/// above does not hide a plain S below while Ctrl is up.
fn consume_bound<'a>(
    slots: impl Iterator<Item = &'a Slot>,
    raw: &Raw,
    player: &Player,
    consumed: &mut Vec<Control>,
) {
    let taken = slots
        .filter(|slot| {
            slot.bind.groups & player.groups != 0
                && (slot.bind.modifier_count() == 0
                    || modifiers_down(&slot.bind, raw, player.devices))
        })
        .flat_map(|slot| slot.bind.source.controls())
        .map(|(_, control)| control)
        .filter(|control| *control != Control::Unbound);
    consumed.extend(taken);
}

/// A binding's run state for a player who could not read it until now:
/// whatever is down when they first can is not a press for them.
fn unread_binding() -> BindingRun {
    BindingRun {
        was_blocked: true,
        ..BindingRun::default()
    }
}

impl Input {
    /// An empty layer with one player, [`PlayerId`]`(0)`, who reads every
    /// device.
    #[must_use]
    pub fn new() -> Self {
        let mut input = Self {
            maps: Vec::new(),
            actions: Vec::new(),
            players: Vec::new(),
            raw: Raw::default(),
            order: Vec::new(),
            notices: Vec::new(),
            join: None,
            listening: None,
            consumed: Vec::new(),
            shadowed: Vec::new(),
            rumble_out: Vec::new(),
            lost: 0,
        };
        let first = input.new_player(Devices::All);
        input.players.push(first);
        input
    }

    fn new_player(&self, devices: Devices) -> Player {
        Player {
            devices,
            last_device: first_device(devices),
            map_enabled: vec![true; self.maps.len()],
            groups: u32::MAX,
            actions: self
                .actions
                .iter()
                .map(|action| ActionRun {
                    bindings: vec![unread_binding(); action.bindings.len()],
                    ..ActionRun::default()
                })
                .collect(),
            any_hit: None,
            rumble: RumbleState::default(),
        }
    }

    // ---- declaring ------------------------------------------------------

    /// Add a map. Maps with a higher `priority` see input first; equal
    /// priorities go in the order added. A new map is enabled for every
    /// player and hides the controls it binds from lower maps
    /// ([`MapConsume::Bound`]).
    pub fn add_map(&mut self, name: &str, priority: i32) -> MapId {
        let id = MapId(index_u16(self.maps.len()));
        self.maps.push(Map {
            name: name.to_string(),
            priority,
            consume: MapConsume::Bound,
            actions: Vec::new(),
        });
        for player in &mut self.players {
            player.map_enabled.push(true);
        }
        self.reorder();
        id
    }

    fn reorder(&mut self) {
        self.order.clear();
        self.order.extend(0..index_u16(self.maps.len()));
        let maps = &self.maps;
        // Stable, so equal priorities keep the order they were added in.
        self.order.sort_by_key(|index| {
            core::cmp::Reverse(maps.get(usize::from(*index)).map_or(0, |map| map.priority))
        });
    }

    /// Add an action to `map`. Names are what a binding file refers to,
    /// so they should be unique within their map. Adding to a map that
    /// does not exist adds to nothing and returns an id that reads as
    /// permanently idle.
    pub fn add_action(&mut self, map: MapId, name: &str, kind: ActionKind) -> ActionId {
        let id = ActionId(index_u16(self.actions.len()));
        let Some(owner) = self.maps.get_mut(usize::from(map.0)) else {
            return ActionId(u16::MAX);
        };
        owner.actions.push(id);
        self.actions.push(Action {
            name: name.to_string(),
            map,
            kind,
            bindings: Vec::new(),
            processors: Vec::new(),
            buffer_micros: 0,
        });
        for player in &mut self.players {
            player.actions.push(ActionRun::default());
        }
        id
    }

    /// Bind `bind` to `action`, after the bindings it already has. What
    /// is bound here is the binding's default, which
    /// [`reset_binding`](Self::reset_binding) returns to.
    ///
    /// Several bindings on one action combine: a button is on while any
    /// of them is, and an axis takes whichever is pushed furthest.
    pub fn bind(&mut self, action: ActionId, bind: Bind) -> BindingRef {
        let Some(target) = self.actions.get_mut(usize::from(action.0)) else {
            return BindingRef {
                action,
                index: u16::MAX,
            };
        };
        let index = index_u16(target.bindings.len());
        target.bindings.push(Slot {
            default_source: bind.source,
            default_modifiers: bind.modifiers,
            bind,
        });
        for player in &mut self.players {
            if let Some(run) = player.actions.get_mut(usize::from(action.0)) {
                run.bindings.push(BindingRun::default());
            }
        }
        BindingRef { action, index }
    }

    /// Add a processor applied to the action's value after its bindings
    /// have been combined.
    pub fn add_processor(&mut self, action: ActionId, processor: Processor) {
        if let Some(target) = self.actions.get_mut(usize::from(action.0)) {
            target.processors.push(processor);
        }
    }

    pub(crate) fn set_processors_of(
        &mut self,
        action: ActionId,
        processors: Vec<Processor>,
    ) -> Result<(), crate::rebind::RebindError> {
        let target = self
            .actions
            .get_mut(usize::from(action.0))
            .ok_or(crate::rebind::RebindError::NoSuchAction)?;
        target.processors = processors;
        Ok(())
    }

    /// Remember each firing of `action` for `ms` milliseconds, so a
    /// press that came slightly early still counts: see
    /// [`take_buffered`](Self::take_buffered).
    pub fn set_buffer(&mut self, action: ActionId, ms: u32) {
        if let Some(target) = self.actions.get_mut(usize::from(action.0)) {
            target.buffer_micros = u64::from(ms) * 1000;
        }
    }

    // ---- maps -----------------------------------------------------------

    /// Enable or disable a map for every player.
    ///
    /// A disabled map's actions go idle (reporting a release if they were
    /// held) and it hides nothing from the maps below it.
    pub fn set_map_enabled(&mut self, map: MapId, enabled: bool) {
        for player in &mut self.players {
            if let Some(flag) = player.map_enabled.get_mut(usize::from(map.0)) {
                *flag = enabled;
            }
        }
    }

    /// Enable or disable a map for one player.
    pub fn set_map_enabled_for(&mut self, player: PlayerId, map: MapId, enabled: bool) {
        if let Some(flag) = self
            .players
            .get_mut(usize::from(player.0))
            .and_then(|player| player.map_enabled.get_mut(usize::from(map.0)))
        {
            *flag = enabled;
        }
    }

    /// Whether a map is enabled for a player.
    #[must_use]
    pub fn map_enabled(&self, player: PlayerId, map: MapId) -> bool {
        self.players
            .get(usize::from(player.0))
            .and_then(|player| player.map_enabled.get(usize::from(map.0)))
            .copied()
            .unwrap_or(false)
    }

    /// Change a map's priority.
    pub fn set_map_priority(&mut self, map: MapId, priority: i32) {
        if let Some(target) = self.maps.get_mut(usize::from(map.0)) {
            target.priority = priority;
        }
        self.reorder();
    }

    /// Change what a map hides from the maps below it.
    pub fn set_map_consume(&mut self, map: MapId, consume: MapConsume) {
        if let Some(target) = self.maps.get_mut(usize::from(map.0)) {
            target.consume = consume;
        }
    }

    // ---- looking things up ----------------------------------------------

    /// The map with this name.
    #[must_use]
    pub fn find_map(&self, name: &str) -> Option<MapId> {
        self.maps
            .iter()
            .position(|map| map.name == name)
            .map(|index| MapId(index_u16(index)))
    }

    /// The action with this name in `map`.
    #[must_use]
    pub fn find_action(&self, map: MapId, name: &str) -> Option<ActionId> {
        self.maps
            .get(usize::from(map.0))?
            .actions
            .iter()
            .copied()
            .find(|action| {
                self.actions
                    .get(usize::from(action.0))
                    .is_some_and(|known| known.name == name)
            })
    }

    /// A map's name.
    #[must_use]
    pub fn map_name(&self, map: MapId) -> Option<&str> {
        self.maps
            .get(usize::from(map.0))
            .map(|map| map.name.as_str())
    }

    /// An action's name.
    #[must_use]
    pub fn action_name(&self, action: ActionId) -> Option<&str> {
        self.actions
            .get(usize::from(action.0))
            .map(|action| action.name.as_str())
    }

    /// An action's kind.
    #[must_use]
    pub fn action_kind(&self, action: ActionId) -> Option<ActionKind> {
        self.actions
            .get(usize::from(action.0))
            .map(|action| action.kind)
    }

    /// How many bindings an action has.
    #[must_use]
    pub fn binding_count(&self, action: ActionId) -> usize {
        self.actions
            .get(usize::from(action.0))
            .map_or(0, |action| action.bindings.len())
    }

    /// One binding as it is now — what a controls screen shows.
    #[must_use]
    pub fn binding(&self, binding: BindingRef) -> Option<&Bind> {
        self.slot(binding).map(|slot| &slot.bind)
    }

    /// The first binding of `action` that is read entirely from the
    /// given kind of device: what a prompt for the action should show
    /// while the player is holding that device. A binding left unbound
    /// is skipped (its unbound parts, in a composite, are not counted).
    #[must_use]
    pub fn prompt(&self, action: ActionId, device: DeviceKind) -> Option<&Bind> {
        let on_pad = matches!(device, DeviceKind::Pad(_));
        self.actions
            .get(usize::from(action.0))?
            .bindings
            .iter()
            .map(|slot| &slot.bind)
            .find(|bind| shown_on(bind, on_pad))
    }

    /// The binding to show `player` a prompt for: the first binding of
    /// `action` in a group the player reads, on the device they are
    /// holding.
    #[must_use]
    pub fn prompt_for(&self, player: PlayerId, action: ActionId) -> Option<&Bind> {
        let groups = self.groups(player);
        let device = self.last_device(player);
        let on_pad = matches!(device, DeviceKind::Pad(_));
        self.actions
            .get(usize::from(action.0))?
            .bindings
            .iter()
            .map(|slot| &slot.bind)
            .filter(|bind| bind.groups & groups != 0)
            .find(|bind| shown_on(bind, on_pad))
    }

    pub(crate) fn slot(&self, binding: BindingRef) -> Option<&Slot> {
        self.actions
            .get(usize::from(binding.action.0))?
            .bindings
            .get(usize::from(binding.index))
    }

    pub(crate) fn slot_mut(&mut self, binding: BindingRef) -> Option<&mut Slot> {
        self.actions
            .get_mut(usize::from(binding.action.0))?
            .bindings
            .get_mut(usize::from(binding.index))
    }

    // ---- players --------------------------------------------------------

    /// Add a player who reads `devices`. Every map is enabled for them.
    ///
    /// Whatever is down on their devices when they are added — the
    /// button they pressed to join — counts as held but fires nothing
    /// until it is let go and pressed again.
    pub fn add_player(&mut self, devices: Devices) -> PlayerId {
        let id = PlayerId(u8::try_from(self.players.len()).unwrap_or(u8::MAX));
        let player = self.new_player(devices);
        self.players.push(player);
        id
    }

    /// How many players there are.
    #[must_use]
    pub fn player_count(&self) -> usize {
        self.players.len()
    }

    /// Change which devices a player reads. Their device in use becomes
    /// the first of the new ones, without a [`Notice::DeviceChanged`].
    /// As with [`add_player`](Self::add_player), what is down on the new
    /// devices fires nothing until it is let go and pressed again.
    pub fn assign(&mut self, player: PlayerId, devices: Devices) {
        if let Some(target) = self.players.get_mut(usize::from(player.0)) {
            target.devices = devices;
            target.last_device = first_device(devices);
            for binding in target
                .actions
                .iter_mut()
                .flat_map(|run| run.bindings.iter_mut())
            {
                binding.was_blocked = true;
            }
        }
    }

    /// Set which binding groups a player reads, one bit per group; see
    /// [`Bind::group`]. Every group by default.
    pub fn set_groups(&mut self, player: PlayerId, groups: u32) {
        if let Some(target) = self.players.get_mut(usize::from(player.0)) {
            target.groups = groups;
        }
    }

    /// The binding groups a player reads.
    #[must_use]
    pub fn groups(&self, player: PlayerId) -> u32 {
        self.players
            .get(usize::from(player.0))
            .map_or(0, |player| player.groups)
    }

    /// The devices a player reads.
    #[must_use]
    pub fn devices(&self, player: PlayerId) -> Devices {
        self.players
            .get(usize::from(player.0))
            .map_or(Devices::None, |player| player.devices)
    }

    /// The device a player used most recently: which glyphs to show.
    #[must_use]
    pub fn last_device(&self, player: PlayerId) -> DeviceKind {
        self.players
            .get(usize::from(player.0))
            .map_or(DeviceKind::KeyboardMouse, |player| player.last_device)
    }

    /// A device no player reads on which a button went down this tick:
    /// somebody pressing to join. Hand the answer to
    /// [`add_player`](Self::add_player).
    #[must_use]
    pub fn join_request(&self) -> Option<Devices> {
        self.join
    }

    /// The first key, button or pushed stick that went down on a
    /// player's devices this tick, bound or not: "press any button".
    /// Nothing for a player whose devices a listening rebind is
    /// listening to; other players are answered as usual.
    #[must_use]
    pub fn any_pressed(&self, player: PlayerId) -> Option<Control> {
        self.players
            .get(usize::from(player.0))
            .and_then(|player| player.any_hit)
    }

    /// What happened this tick that the game may want to react to.
    #[must_use]
    pub fn notices(&self) -> &[Notice] {
        &self.notices
    }

    // ---- feeding --------------------------------------------------------

    /// Feed one window event. Events that are not input are ignored, as
    /// are key repeats and keys outside the vocabulary
    /// ([`KeyCode::Unidentified`](renew_event::KeyCode::Unidentified)).
    ///
    /// Losing focus releases the keyboard and mouse — the system stops
    /// reporting them, so whatever was down is treated as let go — and,
    /// unless [`set_background_pads`](Self::set_background_pads) allows
    /// them, the controllers too: until focus returns, controllers read
    /// as let go, though what they report is followed. When focus
    /// returns, whatever is down — a stick or button held through the
    /// change — counts as held but fires nothing until it is pressed
    /// again. Feed `Focused(true)` before the same frame's controller
    /// events, or a button pressed in that frame counts as held.
    pub fn window_event(&mut self, event: WindowEvent) {
        match event {
            WindowEvent::Key {
                code,
                pressed,
                repeat: false,
            } => self.raw.key(code, pressed),
            WindowEvent::PointerButton { button, pressed } => self.raw.mouse(button, pressed),
            WindowEvent::PointerMotion { dx, dy } => self.raw.motion(dx, dy),
            WindowEvent::PointerMoved { x, y } => self.raw.pointer(x, y),
            WindowEvent::Wheel { dx, dy } => self.raw.wheel(dx, dy),
            WindowEvent::Focused(focused) => {
                let regained = focused && !self.raw.focused();
                self.raw.focus(focused);
                if regained {
                    // Whatever is down when focus returns (a controller
                    // held through it, a key pressed elsewhere) is held,
                    // not pressed.
                    for binding in self
                        .players
                        .iter_mut()
                        .flat_map(|player| player.actions.iter_mut())
                        .flat_map(|run| run.bindings.iter_mut())
                    {
                        binding.was_blocked = true;
                    }
                }
            }
            _ => {}
        }
    }

    /// Feed one controller event. While the window is unfocused and
    /// background controllers are not allowed, buttons and axes are
    /// ignored; connections are always tracked.
    pub fn gamepad_event(&mut self, event: GamepadEvent) {
        if let GamepadEvent::Disconnected { pad } = event
            && pad.index() < PAD_COUNT
        {
            self.lost |= 1u8 << pad.index();
        }
        self.raw.pad_event(event);
    }

    /// Whether controllers are read while the window does not have focus.
    /// Off by default: an unfocused game does not react to a pad, the
    /// usual expectation on a desktop. Turn it on for a game meant to be
    /// played while another window has focus.
    pub fn set_background_pads(&mut self, allowed: bool) {
        self.raw.set_background_pads(allowed);
    }

    /// Whether controllers are read while the window does not have focus.
    #[must_use]
    pub const fn background_pads(&self) -> bool {
        self.raw.background_pads()
    }

    /// Treat every controller as let go: buttons up, axes at rest. For an
    /// application that stops feeding controller events (paused, in the
    /// background) and must not leave anything stuck down. Actions held
    /// by them report a release on the next tick.
    pub fn release_pads(&mut self) {
        self.raw.pads_released();
    }

    /// Treat every device as let go: keyboard, mouse and controllers.
    pub fn release_all(&mut self) {
        self.raw.keyboard_mouse_released();
        self.raw.pads_released();
    }

    /// Ignore every control that is down right now until it has been let
    /// go, on every device.
    ///
    /// For changing context: the press that closed a menu is still down
    /// when gameplay starts reading again, and without this it would
    /// fire whatever gameplay binds to the same control. With several
    /// players, prefer [`suppress_held_on`](Self::suppress_held_on) with
    /// the devices of the player whose context changed.
    pub fn suppress_held(&mut self) {
        self.raw.suppress_held(Devices::All);
    }

    /// Ignore every control that is down right now on `devices` until it
    /// has been let go; other devices are untouched.
    pub fn suppress_held_on(&mut self, devices: Devices) {
        self.raw.suppress_held(devices);
    }

    // ---- the tick -------------------------------------------------------

    /// Advance one tick of `dt_micros` microseconds: turn everything fed
    /// since the last call into action state.
    ///
    /// Readings stay as they are until the next call. A control pressed
    /// and released between two calls still counts as down for the one
    /// tick, so a quick tap is never lost.
    pub fn update(&mut self, dt_micros: u32) {
        self.notices.clear();
        self.track_devices();
        // The devices a listening rebind hears; players on them hear
        // nothing this tick, everyone else plays on.
        let capturing = self.listen(dt_micros);
        let Self {
            maps,
            actions,
            players,
            raw,
            order,
            consumed,
            shadowed,
            rumble_out,
            ..
        } = self;
        let (maps, actions, raw) = (&*maps, &*actions, &mut *raw);
        for player in players.iter_mut() {
            consumed.clear();
            shadowed.clear();
            // While a rebinding listens to a player's devices, none of
            // that player's actions hears anything.
            let mut blocked = capturing.is_some_and(|devices| devices.overlaps(player.devices));
            player.any_hit = if blocked {
                None
            } else {
                raw.first_hit(player.devices, false, &|_| true)
            };
            for map_index in order.iter() {
                let Some(map) = maps.get(usize::from(*map_index)) else {
                    continue;
                };
                let enabled = player
                    .map_enabled
                    .get(usize::from(*map_index))
                    .copied()
                    .unwrap_or(false);
                let live = enabled && !blocked;
                let bound = map
                    .actions
                    .iter()
                    .filter_map(|id| actions.get(usize::from(id.0)));
                if live {
                    // Chords first: a control in use by one is not also
                    // a plain press, in this map or any below it.
                    let slots = bound.clone().flat_map(|action| &action.bindings);
                    shadow_chords(slots, raw, player, consumed, shadowed);
                }
                for id in &map.actions {
                    let (Some(action), Some(run)) = (
                        actions.get(usize::from(id.0)),
                        player.actions.get_mut(usize::from(id.0)),
                    ) else {
                        continue;
                    };
                    let frame = Frame {
                        raw,
                        devices: player.devices,
                        groups: player.groups,
                        live,
                        consumed,
                        shadowed,
                        dt_micros,
                    };
                    evaluate(action, run, &frame);
                }
                if live {
                    match map.consume {
                        MapConsume::None => {}
                        MapConsume::Bound => {
                            let slots = bound.flat_map(|action| &action.bindings);
                            consume_bound(slots, raw, player, consumed);
                        }
                        MapConsume::All => blocked = true,
                    }
                }
            }
            let pad = match (player.devices, player.last_device) {
                (Devices::Pad(pad), _) | (_, DeviceKind::Pad(pad)) => Some(pad),
                _ => None,
            };
            // No motor requests for a controller that is not there.
            let pad = pad.filter(|pad| !raw.pad_missing(pad.index()));
            player.rumble.tick(dt_micros, pad, rumble_out);
        }
        raw.end_tick();
    }

    /// Work out who is using what, and whether anyone is asking to join.
    fn track_devices(&mut self) {
        let raw = &self.raw;
        for (player, id) in self.players.iter_mut().zip(0u8..) {
            let mut used = None;
            let mut still = false;
            let mut consider = |device: DeviceKind| {
                still |= device == player.last_device;
                used = used.or(Some(device));
            };
            if player.devices.keyboard_mouse() && raw.keyboard_mouse_active() {
                consider(DeviceKind::KeyboardMouse);
            }
            for index in 0..PAD_COUNT {
                let pad = GamepadId(u8::try_from(index).unwrap_or(u8::MAX));
                if player.devices.has_pad(pad) && raw.pad_active(index) {
                    consider(DeviceKind::Pad(pad));
                }
            }
            // Using two devices at once keeps the one already in use.
            if let Some(device) = used
                && !still
            {
                player.last_device = device;
                self.notices.push(Notice::DeviceChanged {
                    player: PlayerId(id),
                    device,
                });
            }
        }
        let lost = core::mem::take(&mut self.lost);
        for (player, id) in self.players.iter().zip(0u8..) {
            for index in 0..PAD_COUNT {
                let pad = GamepadId(u8::try_from(index).unwrap_or(u8::MAX));
                let relied_on = match player.devices {
                    Devices::Pad(mine) | Devices::KeyboardMouseAndPad(mine) => mine == pad,
                    Devices::All => player.last_device == DeviceKind::Pad(pad),
                    Devices::None | Devices::KeyboardMouse => false,
                };
                if lost & (1 << index) != 0 && relied_on {
                    self.notices.push(Notice::DeviceLost {
                        player: PlayerId(id),
                        pad,
                    });
                }
            }
        }
        self.join = None;
        let players = &self.players;
        if raw.keyboard_mouse_hit() && !players.iter().any(|player| player.devices.keyboard_mouse())
        {
            self.join = Some(Devices::KeyboardMouse);
        }
        for index in 0..PAD_COUNT {
            let pad = GamepadId(u8::try_from(index).unwrap_or(u8::MAX));
            if self.join.is_none()
                && raw.pad_hit(index)
                && !players.iter().any(|player| player.devices.has_pad(pad))
            {
                self.join = Some(Devices::Pad(pad));
            }
        }
    }

    // ---- reading --------------------------------------------------------

    /// Everything about an action this tick. An unknown player or action
    /// reads as idle.
    #[must_use]
    pub fn reading(&self, player: PlayerId, action: ActionId) -> ActionReading {
        self.players
            .get(usize::from(player.0))
            .and_then(|player| player.actions.get(usize::from(action.0)))
            .map(|run| run.reading)
            .unwrap_or_default()
    }

    /// Whether the action fired on this tick. For a plain press that is
    /// the tick the control went down.
    #[must_use]
    pub fn pressed(&self, player: PlayerId, action: ActionId) -> bool {
        self.reading(player, action).fired
    }

    /// What a per-tick command records for a button action: on for the
    /// tick of a firing and for the rest of a hold that began with one.
    /// A hold that began without a firing — a control already down when
    /// its map was enabled — is left out, so a simulation that derives
    /// press edges from commands sees the same presses
    /// [`pressed`](Self::pressed) reports.
    ///
    /// An action with a [`Interaction::Repeat`] binding is on for exactly
    /// the ticks it fires instead: its repeats are the point, and a bit
    /// left on for the whole hold would carry only the first.
    pub(crate) fn command_on(&self, player: PlayerId, action: ActionId) -> bool {
        let repeats = self
            .actions
            .get(usize::from(action.0))
            .is_some_and(|action| {
                action
                    .bindings
                    .iter()
                    .any(|slot| matches!(slot.bind.interaction, Interaction::Repeat { .. }))
            });
        self.players
            .get(usize::from(player.0))
            .and_then(|player| player.actions.get(usize::from(action.0)))
            .is_some_and(|run| run.reading.fired || (!repeats && run.reading.held && run.armed))
    }

    /// Whether the action is on.
    #[must_use]
    pub fn held(&self, player: PlayerId, action: ActionId) -> bool {
        self.reading(player, action).held
    }

    /// Whether the action stopped being held on this tick.
    #[must_use]
    pub fn released(&self, player: PlayerId, action: ActionId) -> bool {
        self.reading(player, action).released
    }

    /// The action's value as one number, Q16.16.
    #[must_use]
    pub fn axis(&self, player: PlayerId, action: ActionId) -> i32 {
        self.reading(player, action).value[0]
    }

    /// The action's value as a vector, Q16.16.
    #[must_use]
    pub fn axis2(&self, player: PlayerId, action: ActionId) -> [i32; 2] {
        self.reading(player, action).value
    }

    /// The action's value as one number, as a float for presentation.
    #[must_use]
    pub fn axis_f32(&self, player: PlayerId, action: ActionId) -> f32 {
        q16::to_f32(self.axis(player, action))
    }

    /// The action's value as a vector, as floats for presentation.
    #[must_use]
    pub fn axis2_f32(&self, player: PlayerId, action: ActionId) -> [f32; 2] {
        self.axis2(player, action).map(q16::to_f32)
    }

    /// Whether the action fired within its buffer time and nobody has
    /// taken that firing yet.
    #[must_use]
    pub fn buffered(&self, player: PlayerId, action: ActionId) -> bool {
        self.players
            .get(usize::from(player.0))
            .and_then(|player| player.actions.get(usize::from(action.0)))
            .is_some_and(|run| !run.taken && (run.reading.fired || run.buffer_left > 0))
    }

    /// Take a buffered firing: `true` once for each firing, at any point
    /// within the action's buffer time.
    ///
    /// This is how a jump pressed a moment before landing still jumps:
    /// ask every tick while the jump is not possible, and the tick it
    /// becomes possible the answer is still yes.
    pub fn take_buffered(&mut self, player: PlayerId, action: ActionId) -> bool {
        let Some(run) = self
            .players
            .get_mut(usize::from(player.0))
            .and_then(|player| player.actions.get_mut(usize::from(action.0)))
        else {
            return false;
        };
        let available = !run.taken && (run.reading.fired || run.buffer_left > 0);
        run.taken = true;
        run.buffer_left = 0;
        available
    }

    // ---- comparing two runs ---------------------------------------------

    /// A digest of everything that can affect what this layer does next:
    /// FNV-1a over the maps, actions and bindings as they are now, every
    /// player's devices, enabled maps and action state (interaction
    /// timers, smoothing memory, buffers), the raw device state, a
    /// listening rebind, and each player's playing rumble.
    ///
    /// Two layers fed the same calls report the same digest on any
    /// machine and from any toolchain — every field is fed explicitly,
    /// integers little-endian at a stated width — so a replay or the two
    /// ends of a session can check that their input agrees before
    /// blaming the simulation, and a digest stored in a recording stays
    /// comparable.
    ///
    /// Left out, because they are outputs of the last tick and nothing
    /// reads them back: the notices, the join request, and motor
    /// requests not yet drained.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut hasher = Fnv::new();
        self.maps.feed(&mut hasher);
        self.actions.feed(&mut hasher);
        self.players.feed(&mut hasher);
        self.raw.feed(&mut hasher);
        self.order.feed(&mut hasher);
        self.listening.feed(&mut hasher);
        self.lost.feed(&mut hasher);
        hasher.finish()
    }

    // ---- rumble ---------------------------------------------------------

    /// Start a rumble effect for a player. Effects overlap; each motor
    /// runs at the strongest level any of them asks for. The effect goes
    /// to the controller the player is holding, and nowhere while they
    /// are on the keyboard.
    pub fn rumble(&mut self, player: PlayerId, effect: RumbleEffect) {
        if let Some(target) = self.players.get_mut(usize::from(player.0)) {
            target.rumble.play(effect);
        }
    }

    /// Stop every effect a player has playing.
    pub fn stop_rumble(&mut self, player: PlayerId) {
        if let Some(target) = self.players.get_mut(usize::from(player.0)) {
            target.rumble.stop();
        }
    }

    /// Set a player's rumble intensity, Q16.16 from nought (off) to one.
    pub fn set_rumble_scale(&mut self, player: PlayerId, scale: i32) {
        if let Some(target) = self.players.get_mut(usize::from(player.0)) {
            target.rumble.scale = scale.clamp(0, ONE);
        }
    }

    /// Move the motor requests the last ticks produced into `out`, for
    /// the platform's controller seam to carry out.
    pub fn drain_rumble(&mut self, out: &mut Vec<RumbleRequest>) {
        out.append(&mut self.rumble_out);
    }
}

impl Digest for MapId {
    fn feed(&self, hasher: &mut Fnv) {
        self.0.feed(hasher);
    }
}

impl Digest for ActionId {
    fn feed(&self, hasher: &mut Fnv) {
        self.0.feed(hasher);
    }
}

impl Digest for BindingRef {
    fn feed(&self, hasher: &mut Fnv) {
        self.action.feed(hasher);
        self.index.feed(hasher);
    }
}

impl Digest for ActionKind {
    fn feed(&self, hasher: &mut Fnv) {
        hasher.tag(match self {
            Self::Button => 0,
            Self::Axis1 => 1,
            Self::Axis2 => 2,
        });
    }
}

impl Digest for MapConsume {
    fn feed(&self, hasher: &mut Fnv) {
        hasher.tag(match self {
            Self::None => 0,
            Self::Bound => 1,
            Self::All => 2,
        });
    }
}

impl Digest for ActionReading {
    fn feed(&self, hasher: &mut Fnv) {
        let Self {
            value,
            held,
            fired,
            released,
            held_micros,
            progress,
        } = self;
        value.feed(hasher);
        for flag in [held, fired, released] {
            flag.feed(hasher);
        }
        held_micros.feed(hasher);
        progress.feed(hasher);
    }
}

impl Digest for Map {
    fn feed(&self, hasher: &mut Fnv) {
        let Self {
            name,
            priority,
            consume,
            actions,
        } = self;
        name.feed(hasher);
        priority.feed(hasher);
        consume.feed(hasher);
        actions.feed(hasher);
    }
}

impl Digest for Slot {
    fn feed(&self, hasher: &mut Fnv) {
        let Self {
            bind,
            default_source,
            default_modifiers,
        } = self;
        bind.feed(hasher);
        default_source.feed(hasher);
        default_modifiers.feed(hasher);
    }
}

impl Digest for Action {
    fn feed(&self, hasher: &mut Fnv) {
        let Self {
            name,
            map,
            kind,
            bindings,
            processors,
            buffer_micros,
        } = self;
        name.feed(hasher);
        map.feed(hasher);
        kind.feed(hasher);
        bindings.feed(hasher);
        processors.feed(hasher);
        buffer_micros.feed(hasher);
    }
}

impl Digest for BindingRun {
    fn feed(&self, hasher: &mut Fnv) {
        let Self {
            interact,
            memory,
            was_blocked,
            stale,
            hidden,
        } = self;
        interact.feed(hasher);
        memory.feed(hasher);
        for flag in [was_blocked, stale] {
            flag.feed(hasher);
        }
        hidden.feed(hasher);
    }
}

impl Digest for ActionRun {
    fn feed(&self, hasher: &mut Fnv) {
        let Self {
            reading,
            memory,
            press_down,
            buffer_left,
            taken,
            armed,
            bindings,
        } = self;
        reading.feed(hasher);
        memory.feed(hasher);
        for flag in [press_down, taken, armed] {
            flag.feed(hasher);
        }
        buffer_left.feed(hasher);
        bindings.feed(hasher);
    }
}

impl Digest for Player {
    fn feed(&self, hasher: &mut Fnv) {
        let Self {
            devices,
            last_device,
            map_enabled,
            groups,
            actions,
            any_hit,
            rumble,
        } = self;
        devices.feed(hasher);
        last_device.feed(hasher);
        map_enabled.feed(hasher);
        groups.feed(hasher);
        actions.feed(hasher);
        any_hit.feed(hasher);
        rumble.feed(hasher);
    }
}
