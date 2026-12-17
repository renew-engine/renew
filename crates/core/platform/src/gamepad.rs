//! Game controllers — polled, in the standard layout, with no
//! third-party code between this module and the operating system.
//!
//! A [`Gamepads`] is a value an application owns and polls once a frame.
//! It needs no window and no event loop, so a headless tool can read a
//! controller exactly as a game does.
//!
//! # Backends
//!
//! | Platform | Backend | Input | Rumble | Battery |
//! |---|---|---|---|---|
//! | Windows | `XInput`, loaded at run time (`xinput1_4.dll`, then `xinput9_1_0.dll`) | four pads | yes | yes (1.4 only) |
//! | Linux | kernel joystick devices (`/dev/input/js*`) and sysfs, read as files | four pads | no | where sysfs reports it |
//! | anything else | none | — | — | — |
//!
//! A platform with no backend is not an error: [`Gamepads::new`] still
//! succeeds, [`Gamepads::backend`] answers [`GamepadBackend::Unsupported`],
//! and polling reports nothing — the same thing a supported machine with
//! no controller plugged in reports.
//!
//! # Contract
//!
//! - **Events are differences.** [`Gamepads::poll`] compares each pad with
//!   what it was at the previous poll and reports what changed. A button
//!   pressed and released between two polls is not seen; poll every frame.
//! - **A disconnect releases everything.** After
//!   [`GamepadEvent::Disconnected`] the slot's state is at rest, and no
//!   release events are sent for what was held.
//! - **Rumble expires by itself.** Every request carries a duration and
//!   the motors stop when it runs out, at the next poll after the
//!   deadline. Dropping a [`Gamepads`] stops every motor it started.
//! - **Axes are raw.** No dead zone is applied here; a stick at rest
//!   reports whatever the hardware does.

use core::fmt;
use std::time::{Duration, Instant};

use renew_event::{
    GamepadAxis, GamepadButton, GamepadEvent, GamepadId, GamepadInfo, GamepadPower, RumbleRequest,
};

#[cfg(any(target_os = "linux", test))]
#[path = "gamepad_joydev.rs"]
mod joydev;
#[cfg(windows)]
#[path = "gamepad_xinput.rs"]
mod xinput;

/// The backend this platform reads controllers through.
#[cfg(windows)]
type Platform = xinput::System;
/// The backend this platform reads controllers through.
#[cfg(target_os = "linux")]
type Platform = joydev::Joydev;
/// The backend this platform reads controllers through: none.
#[cfg(not(any(windows, target_os = "linux")))]
type Platform = NoBackend;

/// How long an empty slot is left alone before it is looked at again.
///
/// Asking the system about an absent controller is slow on some
/// platforms — milliseconds, per slot — so empty slots are visited one at
/// a time on this interval rather than all of them every frame. A pad
/// plugged in is therefore noticed within about a second.
const SCAN_INTERVAL: Duration = Duration::from_millis(250);

/// How many controllers can be connected at once.
const MAX_PADS: usize = 4;

/// Everything one controller is doing, in the standard layout.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GamepadState {
    /// Buttons that are down, one bit each: [`GamepadButton::bit`].
    pub buttons: u32,
    /// Axis values, indexed by [`GamepadAxis::index`]. Sticks are -1 to 1
    /// (+Y up), triggers 0 to 1.
    pub axes: [f32; 6],
}

impl GamepadState {
    /// Whether `button` is down.
    #[must_use]
    pub const fn pressed(&self, button: GamepadButton) -> bool {
        self.buttons & button.bit() != 0
    }

    /// Where `axis` is: sticks -1 to 1, triggers 0 to 1.
    #[must_use]
    pub const fn axis(&self, axis: GamepadAxis) -> f32 {
        self.axes[axis.index()]
    }
}

/// Which mechanism is reading controllers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GamepadBackend {
    /// Windows `XInput` 1.4: input, rumble and battery.
    XInput14,
    /// Windows `XInput` 9.1.0, the fallback: input and rumble, no battery.
    XInput910,
    /// Linux kernel joystick devices: input, and battery where sysfs has it.
    Joydev,
    /// No controller support on this platform, or the system library is
    /// missing. Polling reports nothing.
    Unsupported,
}

/// Why a controller request was not carried out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GamepadError {
    /// No controller is in that slot.
    NotConnected,
    /// The backend, or this controller, cannot do that.
    Unsupported,
    /// The slot number is past [`Gamepads::MAX_PADS`].
    NoSuchSlot,
    /// The system refused, with this code.
    System(u32),
}

impl fmt::Display for GamepadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConnected => write!(f, "no controller is connected in that slot"),
            Self::Unsupported => write!(f, "the controller backend cannot do that"),
            Self::NoSuchSlot => write!(f, "there is no such controller slot"),
            Self::System(code) => write!(f, "the system refused the controller request ({code})"),
        }
    }
}

impl std::error::Error for GamepadError {}

/// What a platform provides for controllers to work on it.
///
/// One implementation per platform, chosen at compile time. A trait
/// rather than a `cfg` in every method, so that every platform's backend
/// is held to the same signatures by the compiler, and so the polling
/// logic above it can be driven by a scripted one in tests.
trait Backend {
    /// Open the platform's controller interface. Never fails: a backend
    /// that cannot work reports [`GamepadBackend::Unsupported`].
    fn open() -> Self
    where
        Self: Sized;

    /// Which mechanism this is.
    fn kind(&self) -> GamepadBackend;

    /// Look for a newly arrived controller to seat in the empty `slot`.
    /// A backend whose slots are the system's own has nothing to do.
    fn scan(&mut self, _slot: usize) {}

    /// Whether this backend can seat a new controller in any empty slot
    /// it is offered (`true`), rather than finding controllers only in
    /// the slots the system assigned (`false`). A backend that can is
    /// always offered the lowest empty slot, so the first controller
    /// plugged in becomes pad 0 whatever the scan rotation was doing.
    fn seats_anywhere(&self) -> bool {
        false
    }

    /// What the controller in `slot` is doing now, or `None` if the slot
    /// is empty.
    fn read(&mut self, slot: usize) -> Option<GamepadState>;

    /// What the controller in `slot` can do.
    fn info(&self, slot: usize) -> GamepadInfo;

    /// How the controller in `slot` is powered.
    fn power(&self, slot: usize) -> GamepadPower;

    /// Set both motors of the controller in `slot`; nought and nought
    /// stops them.
    fn set_motors(&self, slot: usize, low: u16, high: u16) -> Result<(), GamepadError>;
}

/// The backend of a platform that has none.
///
/// Compiled into test builds everywhere so the code a platform without
/// controller support runs is code some machine has run.
#[cfg(any(not(any(windows, target_os = "linux")), test))]
struct NoBackend;

#[cfg(any(not(any(windows, target_os = "linux")), test))]
impl Backend for NoBackend {
    fn open() -> Self {
        Self
    }

    fn kind(&self) -> GamepadBackend {
        GamepadBackend::Unsupported
    }

    fn read(&mut self, _slot: usize) -> Option<GamepadState> {
        None
    }

    fn info(&self, _slot: usize) -> GamepadInfo {
        GamepadInfo::default()
    }

    fn power(&self, _slot: usize) -> GamepadPower {
        GamepadPower::Unknown
    }

    fn set_motors(&self, _slot: usize, _low: u16, _high: u16) -> Result<(), GamepadError> {
        Err(GamepadError::Unsupported)
    }
}

/// One seat.
#[derive(Debug, Clone, Copy, Default)]
struct Slot {
    connected: bool,
    state: GamepadState,
    info: GamepadInfo,
    /// When the running rumble request ends, if one is running.
    rumble_until: Option<Instant>,
}

/// The polling logic, over whichever backend.
struct Pads<B: Backend> {
    backend: B,
    slots: [Slot; MAX_PADS],
    /// When an empty slot was last looked at; `None` before the first
    /// poll, which looks at all of them.
    last_scan: Option<Instant>,
    /// The empty slot the next scan visits.
    scan_cursor: usize,
}

impl<B: Backend> Pads<B> {
    fn new(backend: B) -> Self {
        Self {
            backend,
            slots: [Slot::default(); MAX_PADS],
            last_scan: None,
            scan_cursor: 0,
        }
    }

    /// Read every controller as of `now` and append what changed.
    fn poll(&mut self, now: Instant, events: &mut Vec<GamepadEvent>) {
        // The first poll looks everywhere, so a pad that was plugged in
        // before the program started is reported on the first frame.
        let scan_all = self.last_scan.is_none();
        let scan_due = self
            .last_scan
            .is_none_or(|last| now.saturating_duration_since(last) >= SCAN_INTERVAL);
        let mut scan_slot = None;
        if scan_due {
            self.last_scan = Some(now);
            scan_slot = if self.backend.seats_anywhere() {
                self.slots.iter().position(|slot| !slot.connected)
            } else {
                self.next_empty_slot()
            };
        }

        for index in 0..MAX_PADS {
            let visit = self.slots[index].connected || scan_all || scan_slot == Some(index);
            if !visit {
                continue;
            }
            if !self.slots[index].connected {
                self.backend.scan(index);
            }
            let read = self.backend.read(index);
            let pad = pad_id(index);
            let slot = &mut self.slots[index];
            match (slot.connected, read) {
                (false, Some(state)) => {
                    slot.connected = true;
                    slot.info = self.backend.info(index);
                    events.push(GamepadEvent::Connected {
                        pad,
                        info: slot.info,
                    });
                    diff(pad, &GamepadState::default(), &state, events);
                    slot.state = state;
                }
                (true, Some(state)) => {
                    diff(pad, &slot.state, &state, events);
                    slot.state = state;
                }
                (true, None) => {
                    *slot = Slot::default();
                    events.push(GamepadEvent::Disconnected { pad });
                }
                (false, None) => {}
            }
            if let Some(until) = slot.rumble_until
                && now >= until
            {
                slot.rumble_until = None;
                // A refusal here means the pad went away, which the next
                // read reports; there is nothing more to stop.
                let _stopped = self.backend.set_motors(index, 0, 0);
            }
        }
    }

    /// The next empty slot after the scan cursor, advancing the cursor.
    fn next_empty_slot(&mut self) -> Option<usize> {
        for step in 0..MAX_PADS {
            let index = (self.scan_cursor + step) % MAX_PADS;
            if !self.slots[index].connected {
                self.scan_cursor = (index + 1) % MAX_PADS;
                return Some(index);
            }
        }
        None
    }

    fn connected(&self, pad: GamepadId) -> Option<&Slot> {
        self.slots.get(pad.index()).filter(|slot| slot.connected)
    }

    /// Carry out a rumble request made at `now`.
    fn rumble(&mut self, now: Instant, request: RumbleRequest) -> Result<(), GamepadError> {
        let index = request.pad.index();
        let slot = self.slots.get_mut(index).ok_or(GamepadError::NoSuchSlot)?;
        if !slot.connected {
            return Err(GamepadError::NotConnected);
        }
        let off = request.duration_ms == 0 || (request.low == 0 && request.high == 0);
        if off {
            slot.rumble_until = None;
            return self.backend.set_motors(index, 0, 0);
        }
        self.backend.set_motors(index, request.low, request.high)?;
        slot.rumble_until = Some(now + Duration::from_millis(u64::from(request.duration_ms)));
        Ok(())
    }

    fn stop_rumble(&mut self) {
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if slot.rumble_until.take().is_some() {
                // A refusal means the pad is gone and so is its rumble.
                let _stopped = self.backend.set_motors(index, 0, 0);
            }
        }
    }
}

/// The controllers attached to this machine.
///
/// Owned by the application and polled once a frame, from one place: two
/// pollers would each see half of the changes.
pub struct Gamepads {
    pads: Pads<Platform>,
}

impl fmt::Debug for Gamepads {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gamepads")
            .field("backend", &self.pads.backend.kind())
            .field("slots", &self.pads.slots)
            .finish_non_exhaustive()
    }
}

impl Default for Gamepads {
    fn default() -> Self {
        Self::new()
    }
}

impl Gamepads {
    /// How many controllers can be connected at once.
    pub const MAX_PADS: usize = MAX_PADS;

    /// Open the platform's controller backend.
    ///
    /// Never fails. Where there is no backend — an unsupported platform,
    /// or a system without the controller library — the result reports
    /// [`GamepadBackend::Unsupported`] and polls as an empty machine.
    #[must_use]
    pub fn new() -> Self {
        Self {
            pads: Pads::new(Platform::open()),
        }
    }

    /// Which mechanism is reading controllers.
    #[must_use]
    pub fn backend(&self) -> GamepadBackend {
        self.pads.backend.kind()
    }

    /// Whether this platform can read controllers at all.
    #[must_use]
    pub fn is_supported(&self) -> bool {
        self.backend() != GamepadBackend::Unsupported
    }

    /// Read every controller and append what changed since the last call.
    ///
    /// Call once per frame. `events` is appended to, never cleared, so a
    /// caller can reuse one buffer; nothing is allocated when nothing
    /// changed and the buffer has room.
    pub fn poll(&mut self, events: &mut Vec<GamepadEvent>) {
        self.pads.poll(Instant::now(), events);
    }

    /// Whether a controller is in `pad`'s slot, as of the last poll.
    #[must_use]
    pub fn is_connected(&self, pad: GamepadId) -> bool {
        self.pads.connected(pad).is_some()
    }

    /// How many controllers are connected, as of the last poll.
    #[must_use]
    pub fn connected_count(&self) -> usize {
        self.pads.slots.iter().filter(|slot| slot.connected).count()
    }

    /// What `pad` was doing at the last poll, or `None` if its slot is empty.
    #[must_use]
    pub fn state(&self, pad: GamepadId) -> Option<GamepadState> {
        self.pads.connected(pad).map(|slot| slot.state)
    }

    /// What `pad` can do, or `None` if its slot is empty.
    #[must_use]
    pub fn info(&self, pad: GamepadId) -> Option<GamepadInfo> {
        self.pads.connected(pad).map(|slot| slot.info)
    }

    /// How `pad` is powered. Asks the system each call; ask on an
    /// interval, not every frame.
    #[must_use]
    pub fn power(&self, pad: GamepadId) -> GamepadPower {
        if self.is_connected(pad) {
            self.pads.backend.power(pad.index())
        } else {
            GamepadPower::Unknown
        }
    }

    /// Run `request.pad`'s motors at the requested strengths for the
    /// requested time, replacing whatever was running there.
    ///
    /// The motors stop at the first [`Self::poll`] after the duration has
    /// passed, so an application that stops polling stops rumbling only
    /// when this value is dropped — keep polling while paused, or call
    /// [`Self::stop_rumble`].
    ///
    /// # Errors
    ///
    /// [`GamepadError::NoSuchSlot`] past the last slot,
    /// [`GamepadError::NotConnected`] for an empty one,
    /// [`GamepadError::Unsupported`] where the backend drives no motors,
    /// and [`GamepadError::System`] when the system refused.
    pub fn rumble(&mut self, request: RumbleRequest) -> Result<(), GamepadError> {
        self.pads.rumble(Instant::now(), request)
    }

    /// Stop every motor on every controller, now.
    ///
    /// For pause, focus loss and shutdown — the moments a motor left
    /// running is a bug a player feels in their hands.
    pub fn stop_rumble(&mut self) {
        self.pads.stop_rumble();
    }
}

impl Drop for Gamepads {
    fn drop(&mut self) {
        self.pads.stop_rumble();
    }
}

/// A slot index as an id. Slots are few, so the conversion cannot fail;
/// saturating keeps that a property rather than an assumption.
fn pad_id(index: usize) -> GamepadId {
    GamepadId(u8::try_from(index).unwrap_or(u8::MAX))
}

/// Append the events that turn `old` into `new`: buttons in layout order,
/// then axes in layout order.
fn diff(pad: GamepadId, old: &GamepadState, new: &GamepadState, events: &mut Vec<GamepadEvent>) {
    let changed = old.buttons ^ new.buttons;
    if changed != 0 {
        for button in GamepadButton::ALL {
            if changed & button.bit() != 0 {
                events.push(GamepadEvent::Button {
                    pad,
                    button,
                    pressed: new.buttons & button.bit() != 0,
                });
            }
        }
    }
    for axis in GamepadAxis::ALL {
        let value = new.axes[axis.index()];
        // Bit comparison: a value that did not change is not news, and a
        // NaN from a broken device must not be news every frame.
        if value.to_bits() != old.axes[axis.index()].to_bits() {
            events.push(GamepadEvent::Axis { pad, axis, value });
        }
    }
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    /// What a scripted backend has been told to report and has been asked
    /// to do.
    #[derive(Default)]
    struct Script {
        /// What each slot reads as; `None` is an empty slot.
        pads: [Option<GamepadState>; MAX_PADS],
        /// Every read, by slot.
        reads: Vec<usize>,
        /// Every motor command: slot, low, high.
        motors: Vec<(usize, u16, u16)>,
        /// Seat new pads in whatever slot is scanned, as joydev does.
        anywhere: bool,
        /// A pad waiting to be found by a scan.
        arriving: Option<GamepadState>,
    }

    /// A backend that reports what its script says.
    struct Scripted(Rc<RefCell<Script>>);

    impl Backend for Scripted {
        fn open() -> Self {
            Self(Rc::default())
        }

        fn kind(&self) -> GamepadBackend {
            GamepadBackend::Unsupported
        }

        fn seats_anywhere(&self) -> bool {
            self.0.borrow().anywhere
        }

        fn scan(&mut self, slot: usize) {
            let mut script = self.0.borrow_mut();
            if script.anywhere
                && let Some(state) = script.arriving.take()
            {
                script.pads[slot] = Some(state);
            }
        }

        fn read(&mut self, slot: usize) -> Option<GamepadState> {
            let mut script = self.0.borrow_mut();
            script.reads.push(slot);
            script.pads[slot]
        }

        fn info(&self, _slot: usize) -> GamepadInfo {
            GamepadInfo {
                rumble: true,
                wireless: true,
            }
        }

        fn power(&self, _slot: usize) -> GamepadPower {
            GamepadPower::Wired
        }

        fn set_motors(&self, slot: usize, low: u16, high: u16) -> Result<(), GamepadError> {
            self.0.borrow_mut().motors.push((slot, low, high));
            Ok(())
        }
    }

    fn scripted() -> (Pads<Scripted>, Rc<RefCell<Script>>) {
        let backend = Scripted::open();
        let script = Rc::clone(&backend.0);
        (Pads::new(backend), script)
    }

    #[test]
    fn diff_reports_each_change_once_in_layout_order() {
        let pad = GamepadId(2);
        let old = GamepadState {
            buttons: GamepadButton::South.bit() | GamepadButton::Start.bit(),
            axes: [0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        };
        let new = GamepadState {
            buttons: GamepadButton::Start.bit() | GamepadButton::DpadLeft.bit(),
            axes: [0.5, 0.0, 0.0, 0.0, 0.0, 1.0],
        };
        let mut events = Vec::new();
        diff(pad, &old, &new, &mut events);
        assert_eq!(
            events,
            vec![
                GamepadEvent::Button {
                    pad,
                    button: GamepadButton::South,
                    pressed: false
                },
                GamepadEvent::Button {
                    pad,
                    button: GamepadButton::DpadLeft,
                    pressed: true
                },
                GamepadEvent::Axis {
                    pad,
                    axis: GamepadAxis::LeftStickX,
                    value: 0.5
                },
                GamepadEvent::Axis {
                    pad,
                    axis: GamepadAxis::RightTrigger,
                    value: 1.0
                },
            ]
        );
        events.clear();
        diff(pad, &new, &new, &mut events);
        assert_eq!(events.len(), 0, "no change, no events: {events:?}");
    }

    /// A backend that can seat a pad anywhere gives the first pad plugged
    /// in after start-up slot 0, however far the scan rotation had got.
    #[test]
    fn a_late_pad_takes_the_lowest_free_slot() {
        let (mut pads, script) = scripted();
        script.borrow_mut().anywhere = true;
        let start = Instant::now();
        let mut events = Vec::new();
        for round in 0..3u32 {
            pads.poll(start + SCAN_INTERVAL * round, &mut events);
        }
        assert_eq!(events.len(), 0, "{events:?}");
        script.borrow_mut().arriving = Some(GamepadState::default());
        pads.poll(start + SCAN_INTERVAL * 3, &mut events);
        assert!(
            matches!(
                events.first(),
                Some(GamepadEvent::Connected {
                    pad: GamepadId(0),
                    ..
                })
            ),
            "{events:?}"
        );
    }

    /// A pad arriving, being used, and leaving, as a scripted backend
    /// reports it: one connect carrying what is already held, changes
    /// only, then one disconnect and silence.
    #[test]
    fn a_pad_connects_changes_and_disconnects_as_events() {
        let (mut pads, script) = scripted();
        let start = Instant::now();
        let mut events = Vec::new();
        let pad = GamepadId(1);
        let held = GamepadState {
            buttons: GamepadButton::South.bit(),
            ..GamepadState::default()
        };

        // Plugged in before the first poll, with a button already down.
        script.borrow_mut().pads[1] = Some(held);
        pads.poll(start, &mut events);
        assert_eq!(
            events,
            vec![
                GamepadEvent::Connected {
                    pad,
                    info: GamepadInfo {
                        rumble: true,
                        wireless: true
                    }
                },
                GamepadEvent::Button {
                    pad,
                    button: GamepadButton::South,
                    pressed: true
                },
            ]
        );
        assert_eq!(pads.connected(pad).map(|slot| slot.state), Some(held));
        assert!(pads.connected(GamepadId(0)).is_none());

        // Nothing changed: nothing is said.
        events.clear();
        pads.poll(start + Duration::from_millis(16), &mut events);
        assert_eq!(events.len(), 0, "{events:?}");

        // The button comes up and a trigger is pulled.
        let mut pulled = GamepadState::default();
        pulled.axes[GamepadAxis::LeftTrigger.index()] = 1.0;
        script.borrow_mut().pads[1] = Some(pulled);
        pads.poll(start + Duration::from_millis(32), &mut events);
        assert_eq!(
            events,
            vec![
                GamepadEvent::Button {
                    pad,
                    button: GamepadButton::South,
                    pressed: false
                },
                GamepadEvent::Axis {
                    pad,
                    axis: GamepadAxis::LeftTrigger,
                    value: 1.0
                },
            ]
        );

        // Unplugged: one event, the slot is empty, and nothing follows.
        events.clear();
        script.borrow_mut().pads[1] = None;
        pads.poll(start + Duration::from_millis(48), &mut events);
        assert_eq!(events, vec![GamepadEvent::Disconnected { pad }]);
        assert!(pads.connected(pad).is_none());
        events.clear();
        pads.poll(start + Duration::from_millis(64), &mut events);
        assert_eq!(events.len(), 0, "{events:?}");
    }

    /// Empty slots are not asked about every frame: all of them on the
    /// first poll, then one per scan interval, in turn — and a pad that
    /// arrives later is still found within a round.
    #[test]
    fn empty_slots_are_visited_one_per_interval() {
        let (mut pads, script) = scripted();
        let start = Instant::now();
        let mut events = Vec::new();
        pads.poll(start, &mut events);
        assert_eq!(script.borrow().reads, vec![0, 1, 2, 3]);

        script.borrow_mut().reads.clear();
        for frame in 1..=10u64 {
            pads.poll(start + Duration::from_millis(frame * 10), &mut events);
        }
        assert_eq!(script.borrow().reads.len(), 0, "inside the interval");

        script.borrow_mut().pads[3] = Some(GamepadState::default());
        for round in 1..=4u64 {
            pads.poll(
                start + SCAN_INTERVAL * 2 * u32::try_from(round).unwrap(),
                &mut events,
            );
        }
        // One empty slot per interval, in turn, until slot 3 is reached;
        // from then on it is read every poll because it is connected,
        // and the scan carries on round to slot 0.
        assert_eq!(script.borrow().reads, vec![1, 2, 3, 0, 3]);
        assert_eq!(
            events,
            vec![GamepadEvent::Connected {
                pad: GamepadId(3),
                info: GamepadInfo {
                    rumble: true,
                    wireless: true
                }
            }]
        );
    }

    /// A rumble request runs the motors, stops them by itself once its
    /// time has passed, and is refused for a slot with nothing in it.
    #[test]
    fn rumble_runs_for_its_duration_and_then_stops() {
        let (mut pads, script) = scripted();
        let start = Instant::now();
        let mut events = Vec::new();
        let pad = GamepadId(0);
        let request = RumbleRequest {
            pad,
            low: 40_000,
            high: 10_000,
            duration_ms: 100,
        };
        assert_eq!(pads.rumble(start, request), Err(GamepadError::NotConnected));
        assert_eq!(
            pads.rumble(start, RumbleRequest::stop(GamepadId(9))),
            Err(GamepadError::NoSuchSlot)
        );

        script.borrow_mut().pads[0] = Some(GamepadState::default());
        pads.poll(start, &mut events);
        assert_eq!(pads.rumble(start, request), Ok(()));
        pads.poll(start + Duration::from_millis(50), &mut events);
        assert_eq!(script.borrow().motors, vec![(0, 40_000, 10_000)]);
        pads.poll(start + Duration::from_millis(100), &mut events);
        pads.poll(start + Duration::from_millis(150), &mut events);
        assert_eq!(
            script.borrow().motors,
            vec![(0, 40_000, 10_000), (0, 0, 0)],
            "stopped once, at the deadline"
        );

        // A running request is stopped on demand, and a request of no
        // strength or no time is a stop.
        script.borrow_mut().motors.clear();
        assert_eq!(pads.rumble(start, request), Ok(()));
        pads.stop_rumble();
        pads.stop_rumble();
        assert_eq!(pads.rumble(start, RumbleRequest::stop(pad)), Ok(()));
        assert_eq!(
            script.borrow().motors,
            vec![(0, 40_000, 10_000), (0, 0, 0), (0, 0, 0)]
        );
    }

    /// A platform with no backend behaves as a machine with no pads.
    #[test]
    fn a_platform_without_a_backend_reports_nothing_and_refuses_requests() {
        let mut pads = Pads::new(NoBackend::open());
        let mut events = Vec::new();
        pads.poll(Instant::now(), &mut events);
        assert_eq!(events.len(), 0, "{events:?}");
        assert_eq!(pads.backend.kind(), GamepadBackend::Unsupported);
        assert_eq!(pads.backend.power(0), GamepadPower::Unknown);
        assert_eq!(pads.backend.info(0), GamepadInfo::default());
        assert_eq!(
            pads.backend.set_motors(0, 1, 1),
            Err(GamepadError::Unsupported)
        );
        assert_eq!(
            pads.rumble(Instant::now(), RumbleRequest::stop(GamepadId(0))),
            Err(GamepadError::NotConnected)
        );
    }

    /// The real backend on the machine running this: every query answers,
    /// nothing panics, and requests to empty slots are refused with a
    /// reason — whatever is or is not plugged in.
    #[test]
    fn the_real_backend_polls_quietly_and_refuses_requests_to_empty_slots() {
        let mut pads = Gamepads::new();
        let mut events = Vec::new();
        for _ in 0..3 {
            pads.poll(&mut events);
        }
        // Nothing but arrivals can be reported by the first polls.
        assert!(events.len() >= pads.connected_count());
        let empty: Vec<GamepadId> = (0..Gamepads::MAX_PADS)
            .map(pad_id)
            .filter(|&pad| !pads.is_connected(pad))
            .collect();
        for pad in empty {
            assert_eq!(pads.state(pad), None);
            assert_eq!(pads.info(pad), None);
            assert_eq!(pads.power(pad), GamepadPower::Unknown);
            assert_eq!(
                pads.rumble(RumbleRequest {
                    pad,
                    low: 1000,
                    high: 1000,
                    duration_ms: 10
                }),
                Err(GamepadError::NotConnected)
            );
        }
        assert_eq!(
            pads.rumble(RumbleRequest::stop(GamepadId(200))),
            Err(GamepadError::NoSuchSlot)
        );
        assert!(!pads.is_connected(GamepadId(200)));
        assert_eq!(
            pads.is_supported(),
            pads.backend() != GamepadBackend::Unsupported
        );
        pads.stop_rumble();
    }

    /// With every slot taken and no way to seat a pad elsewhere, a scan
    /// finds no empty slot to look at and reads only what is connected.
    #[test]
    fn a_scan_with_every_slot_taken_visits_nothing_new() {
        let (mut pads, script) = scripted();
        for pad in &mut script.borrow_mut().pads {
            *pad = Some(GamepadState::default());
        }
        let start = Instant::now();
        let mut events = Vec::new();
        pads.poll(start, &mut events);
        assert_eq!(events.len(), MAX_PADS);
        assert_eq!(pads.next_empty_slot(), None);
        script.borrow_mut().reads.clear();
        pads.poll(start + SCAN_INTERVAL * 2, &mut events);
        assert_eq!(script.borrow().reads, vec![0, 1, 2, 3]);
        assert_eq!(events.len(), MAX_PADS);
    }

    /// The backend of a platform with none says what it is and drives
    /// nothing.
    #[test]
    fn the_polling_logic_asks_its_backend_what_it_is_and_how_a_pad_is_powered() {
        let (pads, _) = scripted();
        assert_eq!(pads.backend.kind(), GamepadBackend::Unsupported);
        assert_eq!(pads.backend.power(0), GamepadPower::Wired);
    }

    #[test]
    fn every_refusal_says_what_was_wrong() {
        assert_eq!(
            GamepadError::NotConnected.to_string(),
            "no controller is connected in that slot"
        );
        assert_eq!(
            GamepadError::Unsupported.to_string(),
            "the controller backend cannot do that"
        );
        assert_eq!(
            GamepadError::NoSuchSlot.to_string(),
            "there is no such controller slot"
        );
        assert_eq!(
            GamepadError::System(5).to_string(),
            "the system refused the controller request (5)"
        );
    }

    #[test]
    fn the_default_set_is_the_opened_one_and_prints_its_backend_and_slots() {
        let pads = Gamepads::default();
        assert_eq!(pads.backend(), Gamepads::new().backend());
        let shown = format!("{pads:?}");
        assert!(
            shown.starts_with("Gamepads {") && shown.contains("slots"),
            "{shown}"
        );
        assert_eq!(pads.power(GamepadId(0)), GamepadPower::Unknown);
    }

    /// A controller described by files under a directory is seated by the
    /// real wrapper: its state, capabilities and power are all readable.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_controller_found_under_a_directory_is_polled_and_its_power_read() {
        let root = std::env::temp_dir().join(format!("renew-gamepads-{}", std::process::id()));
        let dev = root.join("dev");
        let device = root.join("sys").join("js0").join("device");
        std::fs::create_dir_all(&dev).expect("dev dir");
        std::fs::create_dir_all(device.join("capabilities")).expect("caps dir");
        std::fs::create_dir_all(device.join("device").join("power_supply").join("battery"))
            .expect("supply dir");
        std::fs::write(device.join("capabilities").join("abs"), "3003f").expect("abs");
        std::fs::write(
            device.join("capabilities").join("key"),
            "7cdb000000000000 0 0 0 0",
        )
        .expect("key");
        std::fs::write(
            device
                .join("device")
                .join("power_supply")
                .join("battery")
                .join("capacity"),
            "90",
        )
        .expect("capacity");
        let mut record = [0u8; 8];
        record[4..6].copy_from_slice(&1i16.to_ne_bytes());
        record[6] = 0x01;
        record[7] = 0;
        std::fs::write(dev.join("js0"), record).expect("device node");

        let mut pads = Gamepads {
            pads: Pads::new(joydev::Joydev::rooted(&dev, &root.join("sys"), 64)),
        };
        let mut events = Vec::new();
        pads.poll(&mut events);
        let pad = GamepadId(0);
        assert!(pads.is_connected(pad));
        assert_eq!(pads.backend(), GamepadBackend::Joydev);
        assert!(pads.is_supported());
        assert!(
            pads.state(pad)
                .is_some_and(|state| state.pressed(GamepadButton::South))
        );
        assert_eq!(
            pads.power(pad),
            GamepadPower::Battery(renew_event::BatteryLevel::Full)
        );
        assert!(
            pads.info(pad)
                .is_some_and(|info| info.wireless && !info.rumble)
        );
        assert_eq!(
            pads.rumble(RumbleRequest {
                pad,
                low: 1,
                high: 1,
                duration_ms: 10
            }),
            Err(GamepadError::Unsupported)
        );
        drop(pads);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[cfg(windows)]
    #[test]
    fn windows_loads_a_system_controller_library() {
        let pads = Gamepads::new();
        assert!(
            matches!(
                pads.backend(),
                GamepadBackend::XInput14 | GamepadBackend::XInput910
            ),
            "{:?}",
            pads.backend()
        );
    }
}
