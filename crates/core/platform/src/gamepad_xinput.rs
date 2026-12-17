//! The Windows controller backend: `XInput`, loaded at run time.
//!
//! Loaded rather than linked so a machine without the library still
//! starts the program, and so no import library is needed to build one.
//! `xinput1_4.dll` ships with every supported Windows; `xinput9_1_0.dll`
//! is the older system copy, tried second, which reads and rumbles but
//! reports no battery.
//!
//! **Every `unsafe` block of the controller seam is in this file.** What
//! leaves it is a safe value: [`XInput`] owns the loaded library, the
//! function pointers it holds are valid for exactly as long as it lives,
//! and every buffer handed to the system is a local of the right size.

#![allow(unsafe_code)]

use core::ffi::c_void;

use renew_event::{BatteryLevel, GamepadAxis, GamepadButton, GamepadInfo, GamepadPower};

use super::{Backend, GamepadBackend, GamepadError, GamepadState};

/// A loaded module. `HMODULE` is pointer-sized and opaque; held as an
/// integer because nothing here dereferences it.
type Module = isize;

/// What `GetProcAddress` returns before its real signature is known.
type RawFn = unsafe extern "system" fn() -> isize;

type GetStateFn = unsafe extern "system" fn(u32, *mut State) -> u32;
type SetStateFn = unsafe extern "system" fn(u32, *mut Vibration) -> u32;
type GetBatteryFn = unsafe extern "system" fn(u32, u8, *mut Battery) -> u32;
type GetCapabilitiesFn = unsafe extern "system" fn(u32, u32, *mut Capabilities) -> u32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> Module;
    fn GetProcAddress(module: Module, name: *const u8) -> Option<RawFn>;
    fn FreeLibrary(module: Module) -> i32;
}

/// Search only the system directory: a library of this name sitting
/// beside the executable must not be loaded in the system one's place.
const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
const ERROR_SUCCESS: u32 = 0;
const ERROR_DEVICE_NOT_CONNECTED: u32 = 1167;
/// The four user indices the interface defines.
const USER_COUNT: u32 = 4;
/// `XINPUT_FLAG_GAMEPAD`: ask about gamepads only.
const FLAG_GAMEPAD: u32 = 1;
/// `XINPUT_CAPS_WIRELESS`.
const CAPS_WIRELESS: u16 = 0x0002;
/// `BATTERY_DEVTYPE_GAMEPAD`.
const BATTERY_DEVTYPE_GAMEPAD: u8 = 0;
/// The extended state reader's export ordinal in `xinput1_4.dll`. It
/// fills the same structure as the documented one and additionally
/// reports the guide button.
const ORDINAL_GET_STATE_EX: usize = 100;

/// `XINPUT_GAMEPAD`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Pad {
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    left_x: i16,
    left_y: i16,
    right_x: i16,
    right_y: i16,
}

/// `XINPUT_STATE`, with the four trailing bytes the extended reader
/// writes, so one buffer is large enough for either.
#[repr(C)]
#[derive(Default)]
struct State {
    packet: u32,
    pad: Pad,
    reserved: u32,
}

/// `XINPUT_VIBRATION`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Vibration {
    low: u16,
    high: u16,
}

/// `XINPUT_BATTERY_INFORMATION`.
#[repr(C)]
#[derive(Default)]
struct Battery {
    kind: u8,
    level: u8,
}

/// `XINPUT_CAPABILITIES`.
#[repr(C)]
#[derive(Default)]
struct Capabilities {
    kind: u8,
    sub_kind: u8,
    flags: u16,
    pad: Pad,
    vibration: Vibration,
}

// The layouts the system writes into; a wrong size here is memory
// corruption, so it is a build failure instead.
const _: () = assert!(size_of::<Pad>() == 12);
const _: () = assert!(size_of::<State>() == 20);
const _: () = assert!(size_of::<Vibration>() == 4);
const _: () = assert!(size_of::<Battery>() == 2);
const _: () = assert!(size_of::<Capabilities>() == 20);

/// The Windows backend: the system's controller library, if it has one.
pub(super) struct System {
    library: Option<XInput>,
}

impl Backend for System {
    fn open() -> Self {
        Self {
            library: XInput::load(),
        }
    }

    fn kind(&self) -> GamepadBackend {
        match &self.library {
            Some(library) if library.has_battery() => GamepadBackend::XInput14,
            Some(_) => GamepadBackend::XInput910,
            None => GamepadBackend::Unsupported,
        }
    }

    fn read(&mut self, slot: usize) -> Option<GamepadState> {
        self.library.as_ref()?.state(slot)
    }

    fn info(&self, slot: usize) -> GamepadInfo {
        self.library
            .as_ref()
            .map_or_else(GamepadInfo::default, |library| library.info(slot))
    }

    fn power(&self, slot: usize) -> GamepadPower {
        self.library
            .as_ref()
            .map_or(GamepadPower::Unknown, |library| library.power(slot))
    }

    fn set_motors(&self, slot: usize, low: u16, high: u16) -> Result<(), GamepadError> {
        self.library
            .as_ref()
            .ok_or(GamepadError::Unsupported)?
            .set_motors(slot, low, high)
    }
}

/// A loaded `XInput` library and the entry points found in it.
struct XInput {
    module: Module,
    get_state: GetStateFn,
    set_state: SetStateFn,
    get_battery: Option<GetBatteryFn>,
    get_capabilities: Option<GetCapabilitiesFn>,
}

impl XInput {
    /// Load the newest system copy there is, or `None` if there is none.
    fn load() -> Option<Self> {
        Self::load_named("xinput1_4.dll", true)
            .or_else(|| Self::load_named("xinput9_1_0.dll", false))
    }

    fn load_named(name: &str, extended: bool) -> Option<Self> {
        let wide: Vec<u16> = name.encode_utf16().chain(core::iter::once(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives
        // the call, the reserved file argument is null as the interface
        // requires, and the flag is one the function documents.
        let module = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                core::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module == 0 {
            return None;
        }
        let get_state = extended
            .then(|| ordinal(module, ORDINAL_GET_STATE_EX))
            .flatten()
            .or_else(|| symbol(module, b"XInputGetState\0"));
        let set_state = symbol(module, b"XInputSetState\0");
        let (Some(get_state), Some(set_state)) = (get_state, set_state) else {
            // SAFETY: `module` came from a successful load above and
            // nothing has kept a pointer into it.
            unsafe { FreeLibrary(module) };
            return None;
        };
        let get_battery = symbol(module, b"XInputGetBatteryInformation\0");
        let get_capabilities = symbol(module, b"XInputGetCapabilities\0");
        // SAFETY: all four conversions rest on one argument. Each pointer
        // is the library's export of that name (or, for the extended
        // state reader, of the ordinal that names it in this library
        // version), and the target type is that export's documented
        // signature. Function pointers of every signature have one size
        // and representation.
        let table = unsafe {
            Self {
                module,
                get_state: core::mem::transmute::<RawFn, GetStateFn>(get_state),
                set_state: core::mem::transmute::<RawFn, SetStateFn>(set_state),
                get_battery: get_battery
                    .map(|raw| core::mem::transmute::<RawFn, GetBatteryFn>(raw)),
                get_capabilities: get_capabilities
                    .map(|raw| core::mem::transmute::<RawFn, GetCapabilitiesFn>(raw)),
            }
        };
        Some(table)
    }

    /// Whether this library version reports batteries.
    const fn has_battery(&self) -> bool {
        self.get_battery.is_some()
    }

    /// What the pad in `slot` is doing, or `None` if the slot is empty.
    fn state(&self, slot: usize) -> Option<GamepadState> {
        let user = user_index(slot)?;
        let mut raw = State::default();
        // SAFETY: `get_state` points into the library `self.module` keeps
        // loaded; `raw` is a live, writable `State`, which is as large as
        // the largest structure either reader writes.
        let code = unsafe { (self.get_state)(user, &raw mut raw) };
        (code == ERROR_SUCCESS).then(|| translate(&raw.pad))
    }

    /// What the pad in `slot` can do.
    fn info(&self, slot: usize) -> GamepadInfo {
        // Every pad this interface serves is shaped like one that
        // rumbles; assume so when the library cannot say.
        let assumed = GamepadInfo {
            rumble: true,
            wireless: false,
        };
        let (Some(user), Some(get_capabilities)) = (user_index(slot), self.get_capabilities) else {
            return assumed;
        };
        let mut raw = Capabilities::default();
        // SAFETY: `get_capabilities` points into the loaded library and
        // `raw` is a live, writable `Capabilities` of the documented size.
        let code = unsafe { get_capabilities(user, FLAG_GAMEPAD, &raw mut raw) };
        if code != ERROR_SUCCESS {
            return assumed;
        }
        GamepadInfo {
            rumble: raw.vibration.low != 0 || raw.vibration.high != 0,
            wireless: raw.flags & CAPS_WIRELESS != 0,
        }
    }

    /// How the pad in `slot` is powered.
    fn power(&self, slot: usize) -> GamepadPower {
        let (Some(user), Some(get_battery)) = (user_index(slot), self.get_battery) else {
            return GamepadPower::Unknown;
        };
        let mut raw = Battery::default();
        // SAFETY: `get_battery` points into the loaded library and `raw`
        // is a live, writable `Battery` of the documented size.
        let code = unsafe { get_battery(user, BATTERY_DEVTYPE_GAMEPAD, &raw mut raw) };
        if code != ERROR_SUCCESS {
            return GamepadPower::Unknown;
        }
        translate_battery(raw.kind, raw.level)
    }

    /// Set both motors of the pad in `slot`.
    fn set_motors(&self, slot: usize, low: u16, high: u16) -> Result<(), GamepadError> {
        let user = user_index(slot).ok_or(GamepadError::NoSuchSlot)?;
        let mut raw = Vibration { low, high };
        // SAFETY: `set_state` points into the loaded library and `raw` is
        // a live `Vibration` the call only reads.
        let code = unsafe { (self.set_state)(user, &raw mut raw) };
        match code {
            ERROR_SUCCESS => Ok(()),
            ERROR_DEVICE_NOT_CONNECTED => Err(GamepadError::NotConnected),
            other => Err(GamepadError::System(other)),
        }
    }
}

impl Drop for XInput {
    fn drop(&mut self) {
        // SAFETY: `module` is the handle this value loaded and owns; the
        // function pointers into it die with `self`, so nothing can call
        // through them after this.
        unsafe { FreeLibrary(self.module) };
    }
}

/// Look an export up by name. `name` must end in a NUL.
fn symbol(module: Module, name: &'static [u8]) -> Option<RawFn> {
    if name.last() != Some(&0) {
        return None;
    }
    // SAFETY: `module` is a live handle from a successful load, and
    // `name` is a NUL-terminated byte string, checked just above.
    unsafe { GetProcAddress(module, name.as_ptr()) }
}

/// Look an export up by ordinal.
fn ordinal(module: Module, ordinal: usize) -> Option<RawFn> {
    // SAFETY: `module` is a live handle from a successful load. The
    // interface reads a "name" whose high bits are zero as an ordinal and
    // never dereferences it, so a pointer that is only an integer is the
    // documented argument.
    unsafe { GetProcAddress(module, core::ptr::without_provenance(ordinal & 0xFFFF)) }
}

/// A slot as the interface's user index, if it has one.
fn user_index(slot: usize) -> Option<u32> {
    u32::try_from(slot).ok().filter(|user| *user < USER_COUNT)
}

/// The system's button bits, paired with the layout's.
const BUTTONS: [(u16, GamepadButton); 15] = [
    (0x0001, GamepadButton::DpadUp),
    (0x0002, GamepadButton::DpadDown),
    (0x0004, GamepadButton::DpadLeft),
    (0x0008, GamepadButton::DpadRight),
    (0x0010, GamepadButton::Start),
    (0x0020, GamepadButton::Select),
    (0x0040, GamepadButton::LeftStick),
    (0x0080, GamepadButton::RightStick),
    (0x0100, GamepadButton::LeftBumper),
    (0x0200, GamepadButton::RightBumper),
    (0x0400, GamepadButton::Guide),
    (0x1000, GamepadButton::South),
    (0x2000, GamepadButton::East),
    (0x4000, GamepadButton::West),
    (0x8000, GamepadButton::North),
];

/// One raw pad report in the standard layout.
fn translate(pad: &Pad) -> GamepadState {
    let mut state = GamepadState::default();
    for (mask, button) in BUTTONS {
        if pad.buttons & mask != 0 {
            state.buttons |= button.bit();
        }
    }
    state.axes[GamepadAxis::LeftStickX.index()] = stick(pad.left_x);
    state.axes[GamepadAxis::LeftStickY.index()] = stick(pad.left_y);
    state.axes[GamepadAxis::RightStickX.index()] = stick(pad.right_x);
    state.axes[GamepadAxis::RightStickY.index()] = stick(pad.right_y);
    state.axes[GamepadAxis::LeftTrigger.index()] = f32::from(pad.left_trigger) / 255.0;
    state.axes[GamepadAxis::RightTrigger.index()] = f32::from(pad.right_trigger) / 255.0;
    state
}

/// A signed 16-bit stick reading as -1 to 1. The range is lopsided by
/// one count; the extra negative count is folded onto -1 so both ends
/// reach exactly one.
fn stick(raw: i16) -> f32 {
    (f32::from(raw) / 32767.0).max(-1.0)
}

fn translate_battery(kind: u8, level: u8) -> GamepadPower {
    match kind {
        // BATTERY_TYPE_WIRED
        1 => GamepadPower::Wired,
        // BATTERY_TYPE_ALKALINE, BATTERY_TYPE_NIMH
        2 | 3 => GamepadPower::Battery(match level {
            0 => BatteryLevel::Empty,
            1 => BatteryLevel::Low,
            2 => BatteryLevel::Medium,
            _ => BatteryLevel::Full,
        }),
        // BATTERY_TYPE_DISCONNECTED, BATTERY_TYPE_UNKNOWN
        _ => GamepadPower::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_raw_report_lands_in_the_standard_layout() {
        let state = translate(&Pad {
            buttons: 0x1000 | 0x0001 | 0x0200,
            left_trigger: 255,
            right_trigger: 0,
            left_x: i16::MIN,
            left_y: i16::MAX,
            right_x: 0,
            right_y: -16384,
        });
        assert!(state.pressed(GamepadButton::South));
        assert!(state.pressed(GamepadButton::DpadUp));
        assert!(state.pressed(GamepadButton::RightBumper));
        assert!(!state.pressed(GamepadButton::East));
        assert_eq!(
            state.axis(GamepadAxis::LeftStickX).to_bits(),
            (-1.0f32).to_bits()
        );
        assert_eq!(
            state.axis(GamepadAxis::LeftStickY).to_bits(),
            1.0f32.to_bits()
        );
        assert_eq!(
            state.axis(GamepadAxis::LeftTrigger).to_bits(),
            1.0f32.to_bits()
        );
        assert_eq!(
            state.axis(GamepadAxis::RightTrigger).to_bits(),
            0.0f32.to_bits()
        );
        assert!((state.axis(GamepadAxis::RightStickY) + 0.5).abs() < 0.001);
    }

    #[test]
    fn battery_reports_translate() {
        assert_eq!(translate_battery(1, 0), GamepadPower::Wired);
        assert_eq!(
            translate_battery(3, 1),
            GamepadPower::Battery(BatteryLevel::Low)
        );
        assert_eq!(translate_battery(0, 3), GamepadPower::Unknown);
    }

    /// The four slots of a loaded library answer without a controller:
    /// an empty slot is `None`, not a crash, and a motor request to it is
    /// refused as not connected.
    #[test]
    fn every_slot_answers_and_past_the_last_is_refused() {
        let Some(library) = XInput::load() else {
            return;
        };
        for slot in 0..4 {
            if library.state(slot).is_none() {
                assert_eq!(
                    library.set_motors(slot, 0, 0),
                    Err(GamepadError::NotConnected)
                );
                assert_eq!(library.power(slot), GamepadPower::Unknown);
            }
        }
        assert!(library.state(4).is_none());
        assert_eq!(library.set_motors(9, 0, 0), Err(GamepadError::NoSuchSlot));
    }
}
