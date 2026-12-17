//! The Linux controller backend: kernel joystick devices, read as files.
//!
//! The kernel exposes every joystick as `/dev/input/jsN`, a stream of
//! eight-byte records, and describes it under `/sys/class/input/jsN`.
//! Both are plain files, so this backend is ordinary safe code: it opens
//! the device without blocking, reads whole records, and works out which
//! record number means which control from the capability bitmaps sysfs
//! publishes — the kernel numbers a joystick's axes and buttons in a
//! fixed order derived from exactly those bitmaps.
//!
//! What files cannot do is left out and said so: force feedback is
//! uploaded through device-control calls, not writes, so this backend
//! drives no motors.
//!
//! The directories are parameters rather than constants so the whole
//! backend can be driven against a directory of ordinary files.

use std::io::Read;
use std::path::{Path, PathBuf};

use renew_event::{BatteryLevel, GamepadAxis, GamepadButton, GamepadInfo, GamepadPower};

use super::{Backend, GamepadBackend, GamepadError, GamepadState};

/// How many `jsN` numbers are looked at when scanning.
const DEVICE_NUMBERS: u32 = 16;
/// One joystick record: time (4), value (2), kind (1), number (1).
const RECORD: usize = 8;
/// Record kinds.
const KIND_BUTTON: u8 = 0x01;
const KIND_AXIS: u8 = 0x02;
/// Set on the synthetic records that report the state at open time.
const KIND_INIT: u8 = 0x80;

/// Kernel axis codes this layout understands.
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_Z: u16 = 0x02;
const ABS_RX: u16 = 0x03;
const ABS_RY: u16 = 0x04;
const ABS_RZ: u16 = 0x05;
const ABS_GAS: u16 = 0x09;
const ABS_BRAKE: u16 = 0x0a;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;
const ABS_HAT2Y: u16 = 0x15;
const ABS_HAT2X: u16 = 0x14;
/// How many axis codes there are.
const ABS_COUNT: u16 = 0x40;

/// Kernel button codes this layout understands.
const BTN_MISC: u16 = 0x100;
const BTN_JOYSTICK: u16 = 0x120;
const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
const BTN_NORTH: u16 = 0x133;
const BTN_WEST: u16 = 0x134;
const BTN_TL: u16 = 0x136;
const BTN_TR: u16 = 0x137;
const BTN_TL2: u16 = 0x138;
const BTN_TR2: u16 = 0x139;
const BTN_SELECT: u16 = 0x13a;
const BTN_START: u16 = 0x13b;
const BTN_MODE: u16 = 0x13c;
const BTN_THUMBL: u16 = 0x13d;
const BTN_THUMBR: u16 = 0x13e;
const BTN_DPAD_UP: u16 = 0x220;
const BTN_DPAD_DOWN: u16 = 0x221;
const BTN_DPAD_LEFT: u16 = 0x222;
const BTN_DPAD_RIGHT: u16 = 0x223;
/// The last key code.
const KEY_MAX: u16 = 0x2ff;

/// A capability bitmap from sysfs, as a list of set bit numbers' words.
///
/// sysfs prints these as hexadecimal words separated by spaces, most
/// significant word first, each word as wide as the kernel's `long`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Bitmap {
    /// Least significant word first.
    words: Vec<u64>,
    word_bits: u32,
}

impl Bitmap {
    /// Parse sysfs's spelling. Anything that is not hexadecimal makes the
    /// whole bitmap empty: a device that cannot be described is not one
    /// this backend can map.
    fn parse(text: &str, word_bits: u32) -> Self {
        let mut words = Vec::new();
        for word in text.split_whitespace().rev() {
            match u64::from_str_radix(word, 16) {
                Ok(value) => words.push(value),
                Err(_) => return Self::default(),
            }
        }
        Self { words, word_bits }
    }

    fn test(&self, bit: u16) -> bool {
        if self.word_bits == 0 {
            return false;
        }
        let bit = u32::from(bit);
        let word = (bit / self.word_bits) as usize;
        self.words
            .get(word)
            .is_some_and(|value| (value >> (bit % self.word_bits)) & 1 == 1)
    }
}

/// Which record number means which kernel code, for one device.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Mapping {
    /// Kernel axis code of each joystick axis number.
    axes: Vec<u16>,
    /// Kernel button code of each joystick button number.
    buttons: Vec<u16>,
    /// The driver reports its left and top face buttons under each
    /// other's codes. One long-standing driver does, and every pad it
    /// serves would otherwise have those two swapped.
    swapped_face: bool,
    /// Whether any axis reports each trigger. Without one, the digital
    /// trigger buttons stand in for it.
    analog_left_trigger: bool,
    analog_right_trigger: bool,
}

impl Mapping {
    /// Rebuild the kernel's numbering from the two capability bitmaps.
    ///
    /// Axes are numbered in ascending code order. Buttons are numbered
    /// from the joystick range upward first, and the codes below that
    /// range after them — the order the joystick driver assigns.
    fn from_capabilities(abs: &Bitmap, key: &Bitmap, swapped_face: bool) -> Self {
        let axes: Vec<u16> = (0..ABS_COUNT).filter(|code| abs.test(*code)).collect();
        let buttons: Vec<u16> = (BTN_JOYSTICK..=KEY_MAX)
            .chain(BTN_MISC..BTN_JOYSTICK)
            .filter(|code| key.test(*code))
            .collect();
        let has = |codes: &[u16]| codes.iter().any(|code| axes.contains(code));
        Self {
            analog_left_trigger: has(&[ABS_Z, ABS_BRAKE, ABS_HAT2Y]),
            analog_right_trigger: has(&[ABS_RZ, ABS_GAS, ABS_HAT2X]),
            axes,
            buttons,
            swapped_face,
        }
    }

    /// Whether this is a gamepad at all. The kernel marks one by the
    /// bottom face button; a steering wheel, a flight stick or a motion
    /// sensor shows up as a joystick too and has none.
    fn is_gamepad(&self) -> bool {
        self.buttons.contains(&BTN_SOUTH)
    }
}

/// One open device.
struct Device<R> {
    /// The `N` of `jsN`.
    number: u32,
    source: R,
    mapping: Mapping,
    state: GamepadState,
    /// Bytes of a record that has not fully arrived.
    partial: [u8; RECORD],
    partial_len: usize,
}

impl<R: Read> Device<R> {
    fn new(number: u32, source: R, mapping: Mapping) -> Self {
        Self {
            number,
            source,
            mapping,
            state: GamepadState::default(),
            partial: [0; RECORD],
            partial_len: 0,
        }
    }

    /// Read everything waiting and fold it into the state. `false` means
    /// the device is gone.
    fn drain(&mut self) -> bool {
        let mut buffer = [0u8; RECORD * 32];
        loop {
            match self.source.read(&mut buffer) {
                // Nothing more for now. A device node never reports end
                // of file; a plain file standing in for one does.
                Ok(0) => return true,
                Ok(count) => {
                    for byte in &buffer[..count] {
                        self.partial[self.partial_len] = *byte;
                        self.partial_len += 1;
                        if self.partial_len == RECORD {
                            self.partial_len = 0;
                            let record = self.partial;
                            self.apply(record);
                        }
                    }
                }
                Err(error) => match error.kind() {
                    std::io::ErrorKind::WouldBlock => return true,
                    std::io::ErrorKind::Interrupted => {}
                    // Unplugged: the node refuses every read from now on.
                    _ => return false,
                },
            }
        }
    }

    /// Fold one record into the state.
    fn apply(&mut self, record: [u8; RECORD]) {
        let value = i16::from_ne_bytes([record[4], record[5]]);
        let kind = record[6] & !KIND_INIT;
        let number = usize::from(record[7]);
        if kind == KIND_BUTTON {
            if let Some(code) = self.mapping.buttons.get(number) {
                self.button(*code, value != 0);
            }
        } else if kind == KIND_AXIS
            && let Some(code) = self.mapping.axes.get(number)
        {
            self.axis(*code, value);
        }
    }

    fn set_button(&mut self, button: GamepadButton, pressed: bool) {
        if pressed {
            self.state.buttons |= button.bit();
        } else {
            self.state.buttons &= !button.bit();
        }
    }

    fn button(&mut self, code: u16, pressed: bool) {
        let (north, west) = if self.mapping.swapped_face {
            (BTN_WEST, BTN_NORTH)
        } else {
            (BTN_NORTH, BTN_WEST)
        };
        let button = match code {
            BTN_SOUTH => GamepadButton::South,
            BTN_EAST => GamepadButton::East,
            _ if code == north => GamepadButton::North,
            _ if code == west => GamepadButton::West,
            BTN_TL => GamepadButton::LeftBumper,
            BTN_TR => GamepadButton::RightBumper,
            BTN_SELECT => GamepadButton::Select,
            BTN_START => GamepadButton::Start,
            BTN_MODE => GamepadButton::Guide,
            BTN_THUMBL => GamepadButton::LeftStick,
            BTN_THUMBR => GamepadButton::RightStick,
            BTN_DPAD_UP => GamepadButton::DpadUp,
            BTN_DPAD_DOWN => GamepadButton::DpadDown,
            BTN_DPAD_LEFT => GamepadButton::DpadLeft,
            BTN_DPAD_RIGHT => GamepadButton::DpadRight,
            BTN_TL2 => {
                if !self.mapping.analog_left_trigger {
                    self.state.axes[GamepadAxis::LeftTrigger.index()] =
                        f32::from(u8::from(pressed));
                }
                return;
            }
            BTN_TR2 => {
                if !self.mapping.analog_right_trigger {
                    self.state.axes[GamepadAxis::RightTrigger.index()] =
                        f32::from(u8::from(pressed));
                }
                return;
            }
            _ => return,
        };
        self.set_button(button, pressed);
    }

    fn axis(&mut self, code: u16, raw: i16) {
        // The joystick interface rescales every axis to -32767..=32767,
        // whatever the hardware's own range is.
        let signed = (f32::from(raw) / 32767.0).clamp(-1.0, 1.0);
        // A trigger at rest sits at the bottom of that range.
        let pulled = f32::midpoint(signed, 1.0);
        match code {
            ABS_X => self.state.axes[GamepadAxis::LeftStickX.index()] = signed,
            // The kernel's Y grows downward; the layout's grows upward.
            ABS_Y => self.state.axes[GamepadAxis::LeftStickY.index()] = -signed,
            ABS_RX => self.state.axes[GamepadAxis::RightStickX.index()] = signed,
            ABS_RY => self.state.axes[GamepadAxis::RightStickY.index()] = -signed,
            ABS_Z | ABS_BRAKE | ABS_HAT2Y => {
                self.state.axes[GamepadAxis::LeftTrigger.index()] = pulled;
            }
            ABS_RZ | ABS_GAS | ABS_HAT2X => {
                self.state.axes[GamepadAxis::RightTrigger.index()] = pulled;
            }
            ABS_HAT0X => {
                self.set_button(GamepadButton::DpadLeft, raw < -16000);
                self.set_button(GamepadButton::DpadRight, raw > 16000);
            }
            ABS_HAT0Y => {
                self.set_button(GamepadButton::DpadUp, raw < -16000);
                self.set_button(GamepadButton::DpadDown, raw > 16000);
            }
            _ => {}
        }
    }
}

/// A battery percentage as the coarse level controllers are reported in.
fn level_of(percent: u32) -> BatteryLevel {
    match percent {
        0..=9 => BatteryLevel::Empty,
        10..=34 => BatteryLevel::Low,
        35..=74 => BatteryLevel::Medium,
        _ => BatteryLevel::Full,
    }
}

/// The joystick devices of one machine, up to four in slots.
pub(super) struct Joydev {
    /// Where the `jsN` device nodes are.
    device_root: PathBuf,
    /// Where the `jsN` descriptions are.
    sysfs_root: PathBuf,
    /// How wide a word of a sysfs bitmap is.
    word_bits: u32,
    slots: [Option<Device<std::fs::File>>; 4],
}

impl Joydev {
    /// Devices under the given directories.
    pub(super) fn rooted(device_root: &Path, sysfs_root: &Path, word_bits: u32) -> Self {
        Self {
            device_root: device_root.to_path_buf(),
            sysfs_root: sysfs_root.to_path_buf(),
            word_bits,
            slots: [None, None, None, None],
        }
    }

    /// Where the kernel describes joystick `number`.
    fn description(&self, number: u32) -> PathBuf {
        self.sysfs_root.join(format!("js{number}")).join("device")
    }

    /// Work out joystick `number`'s numbering from its description.
    fn mapping(&self, number: u32) -> Mapping {
        let description = self.description(number);
        let bitmap = |name: &str| {
            std::fs::read_to_string(description.join("capabilities").join(name))
                .map(|text| Bitmap::parse(&text, self.word_bits))
                .unwrap_or_default()
        };
        let driver = std::fs::read_link(description.join("device").join("driver")).ok();
        let driver_is_xpad = driver
            .as_deref()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "xpad");
        Mapping::from_capabilities(&bitmap("abs"), &bitmap("key"), driver_is_xpad)
    }
}

impl Backend for Joydev {
    /// The real machine's devices.
    fn open() -> Self {
        Self::rooted(
            Path::new("/dev/input"),
            Path::new("/sys/class/input"),
            usize::BITS,
        )
    }

    fn kind(&self) -> GamepadBackend {
        GamepadBackend::Joydev
    }

    /// Any device can go in any slot, so new ones take the lowest free
    /// slot, as the event vocabulary promises.
    fn seats_anywhere(&self) -> bool {
        true
    }

    /// Look for a gamepad that is not in a slot yet and seat it in `slot`.
    fn scan(&mut self, slot: usize) {
        if self.slots.get(slot).is_none_or(Option::is_some) {
            return;
        }
        for number in 0..DEVICE_NUMBERS {
            let seated = self
                .slots
                .iter()
                .flatten()
                .any(|device| device.number == number);
            if seated {
                continue;
            }
            let path = self.device_root.join(format!("js{number}"));
            let Ok(file) = open_without_blocking(&path) else {
                continue;
            };
            let mapping = self.mapping(number);
            if !mapping.is_gamepad() {
                continue;
            }
            self.slots[slot] = Some(Device::new(number, file, mapping));
            return;
        }
    }

    /// What the pad in `slot` is doing, or `None` if the slot is empty or
    /// its device has gone.
    fn read(&mut self, slot: usize) -> Option<GamepadState> {
        let seat = self.slots.get_mut(slot)?;
        let device = seat.as_mut()?;
        if device.drain() {
            Some(device.state)
        } else {
            *seat = None;
            None
        }
    }

    /// A pad with a battery of its own is not on a cable; that is all
    /// this backend can say about one.
    fn info(&self, slot: usize) -> GamepadInfo {
        GamepadInfo {
            rumble: false,
            wireless: matches!(self.power(slot), GamepadPower::Battery(_)),
        }
    }

    /// Motors are driven through device-control calls, which reading
    /// files cannot make.
    fn set_motors(&self, _slot: usize, _low: u16, _high: u16) -> Result<(), GamepadError> {
        Err(GamepadError::Unsupported)
    }

    /// How the pad in `slot` is powered, where sysfs says.
    fn power(&self, slot: usize) -> GamepadPower {
        let Some(Some(device)) = self.slots.get(slot) else {
            return GamepadPower::Unknown;
        };
        let supplies = self
            .description(device.number)
            .join("device")
            .join("power_supply");
        let Ok(entries) = std::fs::read_dir(supplies) else {
            return GamepadPower::Unknown;
        };
        for entry in entries.flatten() {
            let capacity = std::fs::read_to_string(entry.path().join("capacity"))
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok());
            if let Some(percent) = capacity {
                return GamepadPower::Battery(level_of(percent));
            }
        }
        GamepadPower::Unknown
    }
}

/// Open a device node for reading so that a read with nothing waiting
/// returns at once instead of sleeping.
#[cfg(target_os = "linux")]
fn open_without_blocking(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    /// `O_NONBLOCK`. The value differs on a few architectures.
    #[cfg(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_arch = "mips32r6",
        target_arch = "mips64r6"
    ))]
    const NONBLOCK: i32 = 0o200;
    #[cfg(any(target_arch = "sparc", target_arch = "sparc64"))]
    const NONBLOCK: i32 = 0x4000;
    #[cfg(not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_arch = "mips32r6",
        target_arch = "mips64r6",
        target_arch = "sparc",
        target_arch = "sparc64"
    )))]
    const NONBLOCK: i32 = 0o4000;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(NONBLOCK)
        .open(path)
}

/// Off Linux this backend is only ever driven against plain files, which
/// never block.
#[cfg(not(target_os = "linux"))]
fn open_without_blocking(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The capability bitmaps of a common pad, as sysfs prints them on a
    /// 64-bit kernel: eleven buttons from the bottom face button up, and
    /// six axes plus a hat.
    const KEY: &str = "7cdb000000000000 0 0 0 0";
    const ABS: &str = "3003f";

    fn record(kind: u8, number: u8, value: i16) -> [u8; RECORD] {
        let v = value.to_ne_bytes();
        [0, 0, 0, 0, v[0], v[1], kind, number]
    }

    #[test]
    fn the_kernel_numbering_is_rebuilt_from_the_bitmaps() {
        let mapping =
            Mapping::from_capabilities(&Bitmap::parse(ABS, 64), &Bitmap::parse(KEY, 64), true);
        assert_eq!(
            mapping.axes,
            vec![
                ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ, ABS_HAT0X, ABS_HAT0Y
            ]
        );
        assert_eq!(
            mapping.buttons,
            vec![
                BTN_SOUTH, BTN_EAST, BTN_NORTH, BTN_WEST, BTN_TL, BTN_TR, BTN_SELECT, BTN_START,
                BTN_MODE, BTN_THUMBL, BTN_THUMBR
            ]
        );
        assert!(mapping.is_gamepad());
        assert!(mapping.analog_left_trigger && mapping.analog_right_trigger);
        // The same bitmap in 32-bit words describes the same device.
        let narrow = Bitmap::parse("7cdb0000 0 0 0 0 0 0 0 0 0", 32);
        assert!(narrow.test(BTN_SOUTH) && narrow.test(BTN_THUMBR) && !narrow.test(BTN_TL2));
        assert!(
            !Mapping::from_capabilities(&Bitmap::parse("3", 64), &Bitmap::default(), false)
                .is_gamepad()
        );
    }

    #[test]
    fn records_become_standard_layout_state() {
        let mapping =
            Mapping::from_capabilities(&Bitmap::parse(ABS, 64), &Bitmap::parse(KEY, 64), true);
        let mut stream = Vec::new();
        stream.extend_from_slice(&record(KIND_BUTTON | KIND_INIT, 0, 1)); // south
        stream.extend_from_slice(&record(KIND_BUTTON, 2, 1)); // code "north" on a swapped pad: west
        stream.extend_from_slice(&record(KIND_AXIS, 1, -32767)); // left stick fully up
        stream.extend_from_slice(&record(KIND_AXIS, 2, -32767)); // left trigger at rest
        stream.extend_from_slice(&record(KIND_AXIS, 5, 32767)); // right trigger pulled
        stream.extend_from_slice(&record(KIND_AXIS, 6, -32767)); // hat left
        stream.extend_from_slice(&record(KIND_AXIS, 7, 32767)); // hat down
        let mut device = Device::new(0, stream.as_slice(), mapping);
        assert!(device.drain());
        let state = device.state;
        assert!(state.pressed(GamepadButton::South));
        assert!(state.pressed(GamepadButton::West));
        assert!(!state.pressed(GamepadButton::North));
        assert!(state.pressed(GamepadButton::DpadLeft) && state.pressed(GamepadButton::DpadDown));
        assert_eq!(
            state.axis(GamepadAxis::LeftStickY).to_bits(),
            1.0f32.to_bits()
        );
        assert_eq!(
            state.axis(GamepadAxis::LeftTrigger).to_bits(),
            0.0f32.to_bits()
        );
        assert_eq!(
            state.axis(GamepadAxis::RightTrigger).to_bits(),
            1.0f32.to_bits()
        );
    }

    /// The whole backend against a directory of ordinary files: a device
    /// node, its description, and a slot that fills and reads.
    #[test]
    fn a_described_device_is_seated_and_read() {
        let root = std::env::temp_dir().join(format!("renew-joydev-{}", std::process::id()));
        let dev = root.join("dev");
        let caps = root
            .join("sys")
            .join("js3")
            .join("device")
            .join("capabilities");
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::create_dir_all(&caps).unwrap();
        std::fs::write(caps.join("abs"), ABS).unwrap();
        std::fs::write(caps.join("key"), KEY).unwrap();
        let mut stream = Vec::new();
        stream.extend_from_slice(&record(KIND_BUTTON, 7, 1)); // start
        stream.extend_from_slice(&record(KIND_AXIS, 0, 32767)); // left stick right
        std::fs::write(dev.join("js3"), &stream).unwrap();
        // A joystick that is not a gamepad is passed over.
        let wheel = root
            .join("sys")
            .join("js0")
            .join("device")
            .join("capabilities");
        std::fs::create_dir_all(&wheel).unwrap();
        std::fs::write(wheel.join("abs"), "3").unwrap();
        std::fs::write(wheel.join("key"), "0").unwrap();
        std::fs::write(dev.join("js0"), []).unwrap();

        let mut devices = Joydev::rooted(&dev, &root.join("sys"), 64);
        assert!(devices.read(0).is_none());
        devices.scan(0);
        let state = devices.read(0).expect("the gamepad was seated");
        assert!(state.pressed(GamepadButton::Start));
        assert_eq!(
            state.axis(GamepadAxis::LeftStickX).to_bits(),
            1.0f32.to_bits()
        );
        // Scanning again seats nothing twice.
        devices.scan(1);
        assert!(devices.read(1).is_none());
        assert_eq!(devices.kind(), GamepadBackend::Joydev);
        assert_eq!(devices.power(0), GamepadPower::Unknown);
        assert_eq!(devices.info(0), GamepadInfo::default());
        assert_eq!(devices.set_motors(0, 1, 1), Err(GamepadError::Unsupported));
        // A battery described beside the device is read as a level.
        let supply = root
            .join("sys")
            .join("js3")
            .join("device")
            .join("device")
            .join("power_supply")
            .join("pad-battery");
        std::fs::create_dir_all(&supply).unwrap();
        std::fs::write(
            supply.join("capacity"),
            "42
",
        )
        .unwrap();
        assert_eq!(
            devices.power(0),
            GamepadPower::Battery(BatteryLevel::Medium)
        );
        assert!(devices.info(0).wireless);
        drop(devices);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn battery_percentages_become_levels() {
        assert_eq!(level_of(3), BatteryLevel::Empty);
        assert_eq!(level_of(20), BatteryLevel::Low);
        assert_eq!(level_of(50), BatteryLevel::Medium);
        assert_eq!(level_of(100), BatteryLevel::Full);
    }
}

#[cfg(test)]
mod coverage {
    use std::io::{self, Read};

    use super::*;

    const KEY: &str = "7cdb000000000000 0 0 0 0";
    const ABS: &str = "3003f";

    fn record(kind: u8, number: u8, value: i16) -> [u8; RECORD] {
        let v = value.to_ne_bytes();
        [0, 0, 0, 0, v[0], v[1], kind, number]
    }

    fn mapping(swapped: bool) -> Mapping {
        Mapping::from_capabilities(&Bitmap::parse(ABS, 64), &Bitmap::parse(KEY, 64), swapped)
    }

    /// A source that answers each read with the next scripted result.
    struct Script(std::vec::IntoIter<io::Result<Vec<u8>>>);

    impl Read for Script {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            match self.0.next() {
                Some(Ok(bytes)) => {
                    buffer[..bytes.len()].copy_from_slice(&bytes);
                    Ok(bytes.len())
                }
                Some(Err(error)) => Err(error),
                None => Ok(0),
            }
        }
    }

    fn script(steps: Vec<io::Result<Vec<u8>>>) -> Script {
        Script(steps.into_iter())
    }

    #[test]
    fn a_bitmap_that_is_not_hexadecimal_describes_nothing() {
        let bad = Bitmap::parse("3003f zz", 64);
        assert_eq!(bad, Bitmap::default());
        assert!(!bad.test(0));
        // A bitmap of no word width cannot be asked about a bit.
        assert!(!Bitmap::parse("ff", 0).test(0));
        // Past the last word nothing is set.
        assert!(!Bitmap::parse("1", 64).test(200));
    }

    #[test]
    fn a_record_split_across_reads_is_assembled() {
        let whole = record(KIND_BUTTON, 0, 1);
        let mut device = Device::new(
            0,
            script(vec![Ok(whole[..3].to_vec()), Ok(whole[3..].to_vec())]),
            mapping(false),
        );
        assert!(device.drain());
        assert!(device.state.pressed(GamepadButton::South));
    }

    #[test]
    fn a_read_with_nothing_waiting_or_interrupted_is_not_a_loss() {
        let mut device = Device::new(
            0,
            script(vec![
                Err(io::ErrorKind::Interrupted.into()),
                Ok(record(KIND_BUTTON, 0, 1).to_vec()),
                Err(io::ErrorKind::WouldBlock.into()),
            ]),
            mapping(false),
        );
        assert!(device.drain());
        assert!(device.state.pressed(GamepadButton::South));
    }

    #[test]
    fn a_device_that_fails_to_read_is_gone() {
        let mut device = Device::new(
            0,
            script(vec![Err(io::Error::other("unplugged"))]),
            mapping(false),
        );
        assert!(!device.drain());
    }

    #[test]
    fn records_naming_nothing_this_layout_has_change_nothing() {
        let mut device = Device::new(0, script(vec![]), mapping(false));
        for unknown in [
            record(KIND_BUTTON, 200, 1),
            record(KIND_AXIS, 200, 1),
            record(0x40, 0, 1),
        ] {
            device.apply(unknown);
        }
        assert_eq!(device.state, GamepadState::default());
    }

    #[test]
    fn every_kernel_button_code_becomes_its_layout_button() {
        let cases = [
            (BTN_SOUTH, GamepadButton::South),
            (BTN_EAST, GamepadButton::East),
            (BTN_NORTH, GamepadButton::North),
            (BTN_WEST, GamepadButton::West),
            (BTN_TL, GamepadButton::LeftBumper),
            (BTN_TR, GamepadButton::RightBumper),
            (BTN_SELECT, GamepadButton::Select),
            (BTN_START, GamepadButton::Start),
            (BTN_MODE, GamepadButton::Guide),
            (BTN_THUMBL, GamepadButton::LeftStick),
            (BTN_THUMBR, GamepadButton::RightStick),
            (BTN_DPAD_UP, GamepadButton::DpadUp),
            (BTN_DPAD_DOWN, GamepadButton::DpadDown),
            (BTN_DPAD_LEFT, GamepadButton::DpadLeft),
            (BTN_DPAD_RIGHT, GamepadButton::DpadRight),
        ];
        for (code, expected) in cases {
            let mut device = Device::new(0, script(vec![]), mapping(false));
            device.button(code, true);
            assert_eq!(device.state.buttons, expected.bit(), "{code:#x}");
            device.button(code, false);
            assert_eq!(device.state.buttons, 0, "{code:#x} released");
        }
        let mut device = Device::new(0, script(vec![]), mapping(false));
        device.button(0x2ff, true);
        assert_eq!(device.state.buttons, 0, "an unknown code is ignored");
    }

    #[test]
    fn the_unswapped_face_buttons_keep_their_codes() {
        let mut device = Device::new(0, script(vec![]), mapping(false));
        device.button(BTN_NORTH, true);
        assert!(device.state.pressed(GamepadButton::North));
        let mut device = Device::new(0, script(vec![]), mapping(true));
        device.button(BTN_NORTH, true);
        assert!(device.state.pressed(GamepadButton::West));
    }

    #[test]
    fn digital_triggers_stand_in_only_where_no_axis_reports_one() {
        let no_axes = Mapping::from_capabilities(&Bitmap::default(), &Bitmap::default(), false);
        let mut device = Device::new(0, script(vec![]), no_axes);
        device.button(BTN_TL2, true);
        device.button(BTN_TR2, true);
        assert_eq!(device.state.axis(GamepadAxis::LeftTrigger), 1.0);
        assert_eq!(device.state.axis(GamepadAxis::RightTrigger), 1.0);
        device.button(BTN_TL2, false);
        assert_eq!(device.state.axis(GamepadAxis::LeftTrigger), 0.0);
        // With analog triggers present the buttons are ignored.
        let mut device = Device::new(0, script(vec![]), mapping(false));
        device.button(BTN_TL2, true);
        device.button(BTN_TR2, true);
        assert_eq!(device.state.axis(GamepadAxis::LeftTrigger), 0.0);
        assert_eq!(device.state.axis(GamepadAxis::RightTrigger), 0.0);
    }

    #[test]
    fn every_kernel_axis_code_lands_on_its_layout_axis() {
        let mut device = Device::new(0, script(vec![]), mapping(false));
        device.axis(ABS_X, 32767);
        device.axis(ABS_Y, 32767);
        device.axis(ABS_RX, -32767);
        device.axis(ABS_RY, -32767);
        let state = device.state;
        assert_eq!(state.axis(GamepadAxis::LeftStickX), 1.0);
        assert_eq!(
            state.axis(GamepadAxis::LeftStickY),
            -1.0,
            "kernel Y is down"
        );
        assert_eq!(state.axis(GamepadAxis::RightStickX), -1.0);
        assert_eq!(state.axis(GamepadAxis::RightStickY), 1.0);
        for code in [ABS_Z, ABS_BRAKE, ABS_HAT2Y] {
            let mut device = Device::new(0, script(vec![]), mapping(false));
            device.axis(code, 32767);
            assert_eq!(
                device.state.axis(GamepadAxis::LeftTrigger),
                1.0,
                "{code:#x}"
            );
            device.axis(code, -32767);
            assert_eq!(
                device.state.axis(GamepadAxis::LeftTrigger),
                0.0,
                "{code:#x}"
            );
        }
        for code in [ABS_RZ, ABS_GAS, ABS_HAT2X] {
            let mut device = Device::new(0, script(vec![]), mapping(false));
            device.axis(code, 32767);
            assert_eq!(
                device.state.axis(GamepadAxis::RightTrigger),
                1.0,
                "{code:#x}"
            );
        }
        let mut device = Device::new(0, script(vec![]), mapping(false));
        device.axis(0x3f, 32767);
        assert_eq!(device.state, GamepadState::default());
    }

    #[test]
    fn the_hat_presses_and_releases_the_direction_buttons_past_a_threshold() {
        let mut device = Device::new(0, script(vec![]), mapping(false));
        device.axis(ABS_HAT0X, 32767);
        device.axis(ABS_HAT0Y, -32767);
        assert!(device.state.pressed(GamepadButton::DpadRight));
        assert!(device.state.pressed(GamepadButton::DpadUp));
        device.axis(ABS_HAT0X, -32767);
        device.axis(ABS_HAT0Y, 0);
        assert!(device.state.pressed(GamepadButton::DpadLeft));
        assert!(!device.state.pressed(GamepadButton::DpadRight));
        assert!(!device.state.pressed(GamepadButton::DpadUp));
        assert!(!device.state.pressed(GamepadButton::DpadDown));
    }

    #[test]
    fn battery_levels_change_at_their_boundaries() {
        for (percent, level) in [
            (0, BatteryLevel::Empty),
            (9, BatteryLevel::Empty),
            (10, BatteryLevel::Low),
            (34, BatteryLevel::Low),
            (35, BatteryLevel::Medium),
            (74, BatteryLevel::Medium),
            (75, BatteryLevel::Full),
        ] {
            assert_eq!(level_of(percent), level, "{percent}%");
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("renew-joydev-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("scratch dir");
        root
    }

    fn describe(root: &Path, number: u32, abs: &str, key: &str) {
        let caps = root
            .join("sys")
            .join(format!("js{number}"))
            .join("device")
            .join("capabilities");
        std::fs::create_dir_all(&caps).expect("caps");
        std::fs::write(caps.join("abs"), abs).expect("abs");
        std::fs::write(caps.join("key"), key).expect("key");
    }

    #[test]
    fn a_device_that_goes_away_empties_its_slot_and_a_pad_is_not_seated_twice() {
        let root = scratch("gone");
        let dev = root.join("dev");
        std::fs::create_dir_all(&dev).expect("dev");
        describe(&root, 0, ABS, KEY);
        std::fs::write(dev.join("js0"), record(KIND_BUTTON, 0, 1)).expect("node");
        let mut devices = Joydev::rooted(&dev, &root.join("sys"), 64);
        // Out-of-range slots are never offered a device.
        devices.scan(9);
        assert!(devices.read(9).is_none());
        devices.scan(0);
        assert!(devices.read(0).is_some());
        // The same node is not seated again in a second slot.
        devices.scan(1);
        assert!(devices.read(1).is_none());
        // A slot already holding a pad is left alone by a scan.
        devices.scan(0);
        assert!(devices.read(0).is_some());
        assert_eq!(devices.power(1), GamepadPower::Unknown);
        assert_eq!(devices.power(9), GamepadPower::Unknown);
        drop(devices);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn a_battery_without_a_readable_capacity_is_unknown() {
        let root = scratch("battery");
        let dev = root.join("dev");
        std::fs::create_dir_all(&dev).expect("dev");
        describe(&root, 0, ABS, KEY);
        std::fs::write(dev.join("js0"), []).expect("node");
        let supplies = root
            .join("sys")
            .join("js0")
            .join("device")
            .join("device")
            .join("power_supply");
        std::fs::create_dir_all(supplies.join("empty")).expect("supply");
        std::fs::create_dir_all(supplies.join("garbled")).expect("supply");
        std::fs::write(supplies.join("garbled").join("capacity"), "full").expect("capacity");
        let mut devices = Joydev::rooted(&dev, &root.join("sys"), 64);
        devices.scan(0);
        assert!(devices.read(0).is_some());
        assert_eq!(devices.power(0), GamepadPower::Unknown);
        assert_eq!(devices.info(0), GamepadInfo::default());
        drop(devices);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    /// The driver link named xpad swaps the two face buttons.
    #[cfg(unix)]
    #[test]
    fn a_pad_served_by_the_xpad_driver_has_its_face_buttons_swapped() {
        let root = scratch("xpad");
        let dev = root.join("dev");
        std::fs::create_dir_all(&dev).expect("dev");
        describe(&root, 0, ABS, KEY);
        let inner = root.join("sys").join("js0").join("device").join("device");
        std::fs::create_dir_all(&inner).expect("inner");
        std::os::unix::fs::symlink("/sys/bus/usb/drivers/xpad", inner.join("driver"))
            .expect("link");
        std::fs::write(dev.join("js0"), record(KIND_BUTTON, 2, 1)).expect("node");
        let mut devices = Joydev::rooted(&dev, &root.join("sys"), 64);
        devices.scan(0);
        let state = devices.read(0).expect("seated");
        assert!(state.pressed(GamepadButton::West) && !state.pressed(GamepadButton::North));
        drop(devices);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    /// A node that fails every read, as an unplugged one does, empties
    /// its slot. On Linux a directory opens and then refuses to be read.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_node_that_refuses_reads_empties_its_slot() {
        let root = scratch("refuse");
        let dev = root.join("dev");
        std::fs::create_dir_all(dev.join("js0")).expect("node");
        describe(&root, 0, ABS, KEY);
        let mut devices = Joydev::rooted(&dev, &root.join("sys"), 64);
        devices.scan(0);
        assert!(devices.slots[0].is_some(), "seated while it opens");
        assert!(devices.read(0).is_none());
        assert!(devices.slots[0].is_none(), "the failed device is dropped");
        drop(devices);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }
}
