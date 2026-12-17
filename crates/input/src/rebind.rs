//! Rebinding at run time: listening for the next input, finding
//! conflicts, and going back to the defaults.

use core::fmt;

use renew_event::KeyCode;

use crate::bind::{Part, STICK_DEAD_ZONE};
use crate::control::Control;
use crate::device::Devices;
use crate::digest::{Digest, Fnv};
use crate::interact::Interaction;
use crate::process::Processor;
use crate::system::{ActionId, BindingRef, Input, MapId, Notice};

/// What to do when the control heard is already used by another binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum ConflictPolicy {
    /// Bind it anyway and report how many others use it.
    #[default]
    Allow,
    /// Do not bind it; report the refusal.
    Refuse,
    /// Bind it, and give each binding that used it the control this one
    /// had before — the two trade places.
    Swap,
}

/// How a listening rebind behaves.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RebindOptions {
    /// Which part of the binding to change.
    pub part: Part,
    /// Which devices to listen to. All of them by default; pass a
    /// player's own so one player cannot bind another's controller.
    pub devices: Devices,
    /// The control that abandons the rebind. Escape by default; it can
    /// then never be bound through listening. Heard, and ignored until
    /// released afterwards, only on [`devices`](Self::devices): another
    /// player pressing it plays on.
    pub cancel: Option<Control>,
    /// Controls that are never bound, and keep being listened past.
    pub exclude: Vec<Control>,
    /// What to do when the control is already in use.
    pub conflicts: ConflictPolicy,
    /// Give up after this long, in milliseconds. Nought waits forever.
    pub timeout_ms: u32,
}

impl RebindOptions {
    /// The defaults, for `part`.
    #[must_use]
    pub const fn part(part: Part) -> Self {
        Self {
            part,
            devices: Devices::All,
            cancel: Some(Control::Key(KeyCode::Escape)),
            exclude: Vec::new(),
            conflicts: ConflictPolicy::Allow,
            timeout_ms: 0,
        }
    }
}

impl Default for RebindOptions {
    fn default() -> Self {
        Self::part(Part::Main)
    }
}

/// Another binding that reads the same control with the same modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Conflict {
    /// The other binding.
    pub binding: BindingRef,
    /// The part of it that reads the control.
    pub part: Part,
    /// The map that binding's action is in. Two maps that are never
    /// enabled together can share a control without harm; which pairs
    /// those are is the game's knowledge.
    pub map: MapId,
}

/// Why a binding could not be changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebindError {
    /// There is no such binding.
    NoSuchBinding,
    /// The binding's source has no such part.
    NoSuchPart,
    /// There is no such action.
    NoSuchAction,
}

impl fmt::Display for RebindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchBinding => write!(f, "there is no such binding"),
            Self::NoSuchPart => write!(f, "the binding's source has no such part"),
            Self::NoSuchAction => write!(f, "there is no such action"),
        }
    }
}

impl std::error::Error for RebindError {}

/// A rebind in progress.
pub(crate) struct Listening {
    binding: BindingRef,
    options: RebindOptions,
    elapsed_micros: u64,
    /// Whether a tick has passed since listening began. The press that
    /// opened the rebind prompt belongs to the tick before, and must not
    /// be heard as the answer.
    armed: bool,
}

/// Whether a control carries a whole analog range rather than on/off. A
/// part holding one is rebound only to another: a controller axis, a
/// mouse axis or a wheel.
const fn is_whole_analog(control: Control) -> bool {
    matches!(
        control,
        Control::Axis(_)
            | Control::MotionX
            | Control::MotionY
            | Control::WheelX
            | Control::WheelY
            | Control::PointerX
            | Control::PointerY
    )
}

impl Input {
    /// Start listening: the next control pressed becomes the binding's.
    ///
    /// While listening, players who read any of the listened-to devices
    /// ([`RebindOptions::devices`]) hear nothing; other players play on.
    /// The result arrives as a [`Notice`] from a later
    /// [`update`](Self::update): [`Notice::Rebound`],
    /// [`Notice::RebindRefused`] or [`Notice::RebindCancelled`]. Controls
    /// down on the listened-to devices when it ends, and the cancel
    /// control, are ignored until released, so the answer does not also
    /// fire the action it was just bound to.
    ///
    /// A part that holds a whole analog control (a stick or trigger axis,
    /// mouse motion, the wheel, the pointer) only hears whole analog
    /// controls: a controller axis, a clear movement of the mouse along
    /// one axis, or the wheel. Any other part hears keys, buttons, the
    /// wheel turned up or down, and a stick pushed in a direction. Keys
    /// outside the vocabulary are never heard.
    ///
    /// # Errors
    ///
    /// [`RebindError::NoSuchBinding`] or [`RebindError::NoSuchPart`];
    /// nothing is listening afterwards.
    pub fn start_rebind(
        &mut self,
        binding: BindingRef,
        options: RebindOptions,
    ) -> Result<(), RebindError> {
        let slot = self.slot(binding).ok_or(RebindError::NoSuchBinding)?;
        if slot.bind.source.get(options.part).is_none() {
            return Err(RebindError::NoSuchPart);
        }
        self.listening = Some(Listening {
            binding,
            options,
            elapsed_micros: 0,
            armed: false,
        });
        Ok(())
    }

    /// Whether a rebind is listening.
    #[must_use]
    pub const fn is_rebinding(&self) -> bool {
        self.listening.is_some()
    }

    /// Stop listening without binding anything. No notice is sent: the
    /// caller already knows.
    pub fn cancel_rebind(&mut self) {
        if let Some(listening) = self.listening.take() {
            self.raw.suppress_held(listening.options.devices);
        }
    }

    /// One tick of listening. Returns the devices a rebind was listening
    /// to when the tick began — players reading any of them may not hear
    /// this tick.
    pub(crate) fn listen(&mut self, dt_micros: u32) -> Option<Devices> {
        let mut listening = self.listening.take()?;
        let devices = listening.options.devices;
        if !listening.armed {
            listening.armed = true;
            self.listening = Some(listening);
            return Some(devices);
        }
        listening.elapsed_micros = listening
            .elapsed_micros
            .saturating_add(u64::from(dt_micros));
        let binding = listening.binding;
        let options = &listening.options;
        let part = options.part;
        let timed_out = options.timeout_ms != 0
            && listening.elapsed_micros >= u64::from(options.timeout_ms) * 1000;
        let cancelled = options.cancel.is_some_and(|cancel| {
            self.raw
                .first_hit(devices, is_whole_analog(cancel), &|control| {
                    control == cancel
                })
                .is_some()
        });
        if timed_out || cancelled {
            self.raw.suppress_held(devices);
            if let Some(cancel) = options.cancel {
                self.raw.suppress_control(cancel, devices);
            }
            self.notices.push(Notice::RebindCancelled { binding, part });
            return Some(devices);
        }
        let slot = self.slot(binding);
        let existing = slot.and_then(|slot| slot.bind.source.get(part));
        // An unbound part says nothing about what it is for, so what it
        // was first bound to decides: a stick part cleared and then bound
        // by listening must hear a whole axis again, not half of one.
        let shape = match existing {
            Some(Control::Unbound) => slot.and_then(|slot| slot.default_source.get(part)),
            other => other,
        };
        let whole = shape.is_some_and(is_whole_analog);
        let heard = self.raw.first_hit(devices, whole, &|control| {
            !options.exclude.contains(&control) && Some(control) != options.cancel
        });
        let Some(control) = heard else {
            self.listening = Some(listening);
            return Some(devices);
        };
        self.raw.suppress_held(devices);
        let conflicts = self.conflicts(binding, part, control);
        let count = u16::try_from(conflicts.len()).unwrap_or(u16::MAX);
        if options.conflicts == ConflictPolicy::Refuse && count > 0 {
            self.notices.push(Notice::RebindRefused {
                binding,
                part,
                control,
                conflicts: count,
            });
            return Some(devices);
        }
        if options.conflicts == ConflictPolicy::Swap
            && let Some(previous) = existing
        {
            for conflict in &conflicts {
                // A conflict was found by reading this very slot and
                // part, so the write cannot miss.
                let _swapped = self.rebind(conflict.binding, conflict.part, previous);
            }
        }
        let _bound = self.rebind(binding, part, control);
        self.notices.push(Notice::Rebound {
            binding,
            part,
            control,
            conflicts: count,
        });
        Some(devices)
    }

    /// Every other place `control` is already read with the same
    /// modifiers as `binding` has, in a binding group it shares — what a
    /// controls screen warns about before, or after, putting `control` in
    /// `part` of `binding`. A control conflicts with any control that
    /// [overlaps](Control::overlaps) it, so a whole stick axis conflicts
    /// with either of its halves; [`Control::Unbound`] conflicts with
    /// nothing.
    #[must_use]
    pub fn conflicts(&self, binding: BindingRef, part: Part, control: Control) -> Vec<Conflict> {
        let Some(target) = self.slot(binding) else {
            return Vec::new();
        };
        let modifiers = target.bind.modifiers;
        let groups = target.bind.groups;
        let mut found = Vec::new();
        for (action, id) in self.actions.iter().zip(0u16..) {
            for (slot, index) in action.bindings.iter().zip(0u16..) {
                let here = BindingRef {
                    action: ActionId(id),
                    index,
                };
                // Bindings no one player can read together cannot clash.
                if !slot.bind.same_modifiers(modifiers) || slot.bind.groups & groups == 0 {
                    continue;
                }
                for (other_part, other) in slot.bind.source.controls() {
                    let itself = here == binding && other_part == part;
                    if other.overlaps(control) && !itself {
                        found.push(Conflict {
                            binding: here,
                            part: other_part,
                            map: action.map,
                        });
                    }
                }
            }
        }
        found
    }

    /// Put `control` in `part` of `binding`, directly.
    ///
    /// # Errors
    ///
    /// [`RebindError::NoSuchBinding`] or [`RebindError::NoSuchPart`];
    /// nothing changes.
    pub fn rebind(
        &mut self,
        binding: BindingRef,
        part: Part,
        control: Control,
    ) -> Result<(), RebindError> {
        let slot = self.slot_mut(binding).ok_or(RebindError::NoSuchBinding)?;
        if slot.bind.source.set(part, control) {
            Ok(())
        } else {
            Err(RebindError::NoSuchPart)
        }
    }

    /// Replace a binding's modifiers.
    ///
    /// # Errors
    ///
    /// [`RebindError::NoSuchBinding`]; nothing changes.
    pub fn set_modifiers(
        &mut self,
        binding: BindingRef,
        modifiers: [Option<Control>; 2],
    ) -> Result<(), RebindError> {
        let slot = self.slot_mut(binding).ok_or(RebindError::NoSuchBinding)?;
        slot.bind.modifiers = modifiers;
        Ok(())
    }

    /// Replace a binding's processors: what an options screen does to
    /// apply a sensitivity, an inverted axis or a dead zone. Not part of
    /// what [`reset_binding`](Self::reset_binding) restores or what the
    /// binding text holds: tuning is the game's setting to keep.
    ///
    /// A binding that starts with the default
    /// [`STICK_DEAD_ZONE`](crate::STICK_DEAD_ZONE) (every
    /// [`Bind::stick`](crate::Bind::stick)) keeps it unless the new list
    /// holds a dead zone of its own, exactly as
    /// [`Bind::with`](crate::Bind::with) does, so a sensitivity slider
    /// does not bring stick drift back. To read such a stick with no
    /// zone at all, pass a zero one (`RadialDeadZone { inner: 0, outer:
    /// q16::ONE }`).
    ///
    /// # Errors
    ///
    /// [`RebindError::NoSuchBinding`]; nothing changes.
    pub fn set_binding_processors(
        &mut self,
        binding: BindingRef,
        mut processors: Vec<Processor>,
    ) -> Result<(), RebindError> {
        let slot = self.slot_mut(binding).ok_or(RebindError::NoSuchBinding)?;
        let had_default = slot.bind.processors.first() == Some(&STICK_DEAD_ZONE);
        let has_zone = processors.iter().any(|processor| {
            matches!(
                processor,
                Processor::RadialDeadZone { .. } | Processor::AxialDeadZone { .. }
            )
        });
        if had_default && !has_zone {
            processors.insert(0, STICK_DEAD_ZONE);
        }
        slot.bind.processors = processors;
        Ok(())
    }

    /// Replace a binding's interaction: a hold-or-toggle switch, say. A
    /// pattern in progress carries on under the new rule from the next
    /// tick.
    ///
    /// # Errors
    ///
    /// [`RebindError::NoSuchBinding`]; nothing changes.
    pub fn set_interaction(
        &mut self,
        binding: BindingRef,
        interaction: Interaction,
    ) -> Result<(), RebindError> {
        let slot = self.slot_mut(binding).ok_or(RebindError::NoSuchBinding)?;
        slot.bind.interaction = interaction;
        Ok(())
    }

    /// Replace a binding's press point, Q16.16; values below the smallest
    /// step count as that step.
    ///
    /// # Errors
    ///
    /// [`RebindError::NoSuchBinding`]; nothing changes.
    pub fn set_press_point(&mut self, binding: BindingRef, point: i32) -> Result<(), RebindError> {
        let slot = self.slot_mut(binding).ok_or(RebindError::NoSuchBinding)?;
        slot.bind.press_point = point;
        Ok(())
    }

    /// Replace the processors applied to an action's combined value.
    ///
    /// # Errors
    ///
    /// [`RebindError::NoSuchAction`]; nothing changes.
    pub fn set_action_processors(
        &mut self,
        action: ActionId,
        processors: Vec<Processor>,
    ) -> Result<(), RebindError> {
        self.set_processors_of(action, processors)
    }

    /// Leave a binding reading nothing: every part becomes
    /// [`Control::Unbound`] and its modifiers are cleared. The binding
    /// keeps its place, so [`BindingRef`]s and the positions in a binding
    /// file stay valid, and [`reset_binding`](Self::reset_binding) brings
    /// the default back. In text it reads `map/action#n = none`, or each
    /// part `none` for a composite (`axis2(none, none, none, none)`).
    ///
    /// # Errors
    ///
    /// [`RebindError::NoSuchBinding`]; nothing changes.
    pub fn unbind(&mut self, binding: BindingRef) -> Result<(), RebindError> {
        let slot = self.slot_mut(binding).ok_or(RebindError::NoSuchBinding)?;
        for part in slot.bind.source.parts() {
            slot.bind.source.set(*part, Control::Unbound);
        }
        slot.bind.modifiers = [None, None];
        Ok(())
    }

    /// Whether a binding reads what it was first bound to.
    #[must_use]
    pub fn is_default(&self, binding: BindingRef) -> bool {
        self.slot(binding).is_none_or(|slot| {
            slot.bind.source == slot.default_source && slot.bind.modifiers == slot.default_modifiers
        })
    }

    /// Put one binding back to what it was first bound to.
    pub fn reset_binding(&mut self, binding: BindingRef) {
        if let Some(slot) = self.slot_mut(binding) {
            slot.bind.source = slot.default_source;
            slot.bind.modifiers = slot.default_modifiers;
        }
    }

    /// Put every binding of an action back.
    pub fn reset_action(&mut self, action: ActionId) {
        if let Some(target) = self.actions.get_mut(usize::from(action.0)) {
            for slot in &mut target.bindings {
                slot.bind.source = slot.default_source;
                slot.bind.modifiers = slot.default_modifiers;
            }
        }
    }

    /// Put every binding of every action back.
    pub fn reset_all(&mut self) {
        for action in &mut self.actions {
            for slot in &mut action.bindings {
                slot.bind.source = slot.default_source;
                slot.bind.modifiers = slot.default_modifiers;
            }
        }
    }
}

impl Digest for ConflictPolicy {
    fn feed(&self, hasher: &mut Fnv) {
        hasher.tag(match self {
            Self::Allow => 0,
            Self::Refuse => 1,
            Self::Swap => 2,
        });
    }
}

impl Digest for RebindOptions {
    fn feed(&self, hasher: &mut Fnv) {
        let Self {
            part,
            devices,
            cancel,
            exclude,
            conflicts,
            timeout_ms,
        } = self;
        part.feed(hasher);
        devices.feed(hasher);
        cancel.feed(hasher);
        exclude.feed(hasher);
        conflicts.feed(hasher);
        timeout_ms.feed(hasher);
    }
}

impl Digest for Listening {
    fn feed(&self, hasher: &mut Fnv) {
        let Self {
            binding,
            options,
            elapsed_micros,
            armed,
        } = self;
        binding.feed(hasher);
        options.feed(hasher);
        elapsed_micros.feed(hasher);
        armed.feed(hasher);
    }
}

#[cfg(test)]
mod coverage {
    use super::*;
    use crate::digest::check::{assert_all_distinct, of};
    use crate::system::ActionId;

    #[test]
    fn each_refusal_says_what_was_missing() {
        assert_eq!(
            RebindError::NoSuchBinding.to_string(),
            "there is no such binding"
        );
        assert_eq!(
            RebindError::NoSuchPart.to_string(),
            "the binding's source has no such part"
        );
        assert_eq!(
            RebindError::NoSuchAction.to_string(),
            "there is no such action"
        );
    }

    #[test]
    fn every_conflict_policy_and_option_has_its_own_digest() {
        assert_all_distinct(&[
            ConflictPolicy::Allow,
            ConflictPolicy::Refuse,
            ConflictPolicy::Swap,
        ]);
        let base = RebindOptions::part(Part::Main);
        let mut excluded = base.clone();
        excluded.exclude.push(Control::Unbound);
        let mut options = vec![base.clone(), excluded];
        let tweaks: [fn(&mut RebindOptions); 5] = [
            |o| o.part = Part::X,
            |o| o.devices = Devices::KeyboardMouse,
            |o| o.cancel = None,
            |o| o.conflicts = ConflictPolicy::Swap,
            |o| o.timeout_ms = 5,
        ];
        for tweak in tweaks {
            let mut other = base.clone();
            tweak(&mut other);
            options.push(other);
        }
        assert_all_distinct(&options);
    }

    #[test]
    fn a_listening_rebind_digests_its_binding_progress_and_arming() {
        let binding = BindingRef {
            action: ActionId(0),
            index: 0,
        };
        let listening = |binding, elapsed_micros, armed| Listening {
            binding,
            options: RebindOptions::part(Part::Main),
            elapsed_micros,
            armed,
        };
        let digests = [
            of(&listening(binding, 0, false)),
            of(&listening(binding, 0, true)),
            of(&listening(binding, 1, false)),
            of(&listening(
                BindingRef {
                    action: ActionId(0),
                    index: 1,
                },
                0,
                false,
            )),
            of(&listening(
                BindingRef {
                    action: ActionId(1),
                    index: 0,
                },
                0,
                false,
            )),
        ];
        let unique: std::collections::BTreeSet<u64> = digests.into_iter().collect();
        assert_eq!(unique.len(), 5);
        assert_eq!(
            of(&listening(binding, 4, true)),
            of(&listening(binding, 4, true))
        );
    }
}
