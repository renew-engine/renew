//! A typed settings store, persisted as JSON.
//!
//! Every setting is **defined** once with a default, which fixes its
//! type and, optionally, the range or the choices it accepts. After that
//! a value can only be set to something its definition allows, so code
//! reading a setting never has to cope with the wrong type or a value
//! out of range — whether the value came from an options menu or from a
//! file somebody edited by hand.
//!
//! The file is one JSON object, keys sorted, written atomically with a
//! backup. Reading is forgiving in the way a hand-edited file needs:
//! comments and trailing commas are accepted, a value of the wrong type
//! or out of range (a number too large for a double among them) is
//! reported and its default kept, and keys this build does not know are
//! reported, kept, and written back on the next save (so running an
//! older build does not erase a newer build's settings).
//!
//! The file records no write stamp, so of its copies a valid file is
//! always used — a hand edit is never overridden by a temporary file an
//! interrupted save left behind — and the temporary is used only when
//! the file itself is missing or not a JSON object.

use crate::atomic::AtomicFile;
use crate::error::SaveError;
use renew_json::tree::{Number, Tree};
use renew_json::{Json, Kind, relaxed};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The largest settings file that will be read: 16 MiB.
const MAX_FILE: usize = 16 << 20;

/// One setting's value.
#[derive(Clone, Debug, PartialEq)]
pub enum Setting {
    /// On or off.
    Bool(bool),
    /// A whole number.
    Int(i64),
    /// A number with a fraction. Always finite.
    Float(f64),
    /// Text, or one of a fixed set of choices.
    Text(String),
}

impl Setting {
    const fn type_name(&self) -> &'static str {
        match self {
            Self::Bool(_) => "a boolean",
            Self::Int(_) => "a whole number",
            Self::Float(_) => "a number",
            Self::Text(_) => "text",
        }
    }

    fn to_tree(&self) -> Tree {
        match self {
            Self::Bool(value) => Tree::from(*value),
            Self::Int(value) => Tree::from(*value),
            Self::Float(value) => Tree::from(*value),
            Self::Text(value) => Tree::from(value.as_str()),
        }
    }
}

impl From<bool> for Setting {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<i64> for Setting {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<f64> for Setting {
    fn from(value: f64) -> Self {
        Self::Float(value)
    }
}

impl From<&str> for Setting {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

/// What a definition allows beyond the type.
#[derive(Clone, Debug)]
enum Constraint {
    None,
    IntRange(i64, i64),
    FloatRange(f64, f64),
    Choices(Vec<String>),
}

#[derive(Clone, Debug)]
struct Slot {
    default: Setting,
    value: Setting,
    constraint: Constraint,
}

/// Identifies a change listener, for [`Settings::unsubscribe`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ListenerId(u64);

/// What applying a settings file did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadReport {
    /// How many defined settings took a value from the file.
    pub applied: usize,
    /// Keys in the file that no setting is defined for, sorted. They are
    /// kept and written back on save.
    pub unknown: Vec<String>,
    /// Keys whose value was of the wrong type or out of range, sorted.
    /// Those settings keep the value they had.
    pub invalid: Vec<String>,
}

/// Listeners are `Send + Sync` so that `Settings` can live in a shared
/// resource or move to another thread.
type Listener = Box<dyn FnMut(&str, &Setting) + Send + Sync>;

/// A set of defined settings and their current values.
#[derive(Default)]
pub struct Settings {
    slots: BTreeMap<String, Slot>,
    /// Members of a loaded file that no setting is defined for.
    unknown: BTreeMap<String, Tree>,
    revision: u64,
    changed: BTreeSet<String>,
    listeners: Vec<(ListenerId, Listener)>,
    next_listener: u64,
}

impl core::fmt::Debug for Settings {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Settings")
            .field("slots", &self.slots)
            .field("unknown", &self.unknown)
            .field("revision", &self.revision)
            .field("changed", &self.changed)
            .field("listeners", &self.listeners.len())
            .finish_non_exhaustive()
    }
}

impl Settings {
    /// No settings defined.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn define_slot(&mut self, key: &str, default: Setting, constraint: Constraint) -> &mut Self {
        let mut slot = Slot {
            value: default.clone(),
            default,
            constraint,
        };
        // A file read before this setting was defined may already have
        // said what it should be: a subsystem can define its settings
        // when it starts, long after the file was loaded at boot.
        let loaded = self
            .unknown
            .remove(key)
            .and_then(|member| setting_from(&member))
            .and_then(|value| Self::admit(key, &slot, value).ok());
        if let Some(value) = loaded {
            slot.value = value;
        }
        self.slots.insert(key.to_owned(), slot);
        self
    }

    /// Define a setting with no constraint beyond its type. Defining a
    /// key again replaces the earlier definition and resets its value.
    ///
    /// For this and the other `define_*` methods: if a file loaded
    /// earlier already carried a value for the key (it was reported as
    /// unknown then), a value the definition allows is taken up now, so
    /// settings may be defined before or after the file is read.
    pub fn define(&mut self, key: &str, default: impl Into<Setting>) -> &mut Self {
        let default = match default.into() {
            Setting::Float(value) if !value.is_finite() => Setting::Float(0.0),
            other => other,
        };
        self.define_slot(key, default, Constraint::None)
    }

    /// Define a whole-number setting limited to `min..=max`. The default
    /// is clamped into the range; reversed bounds are swapped.
    pub fn define_int(&mut self, key: &str, default: i64, min: i64, max: i64) -> &mut Self {
        let (min, max) = (min.min(max), min.max(max));
        self.define_slot(
            key,
            Setting::Int(default.clamp(min, max)),
            Constraint::IntRange(min, max),
        )
    }

    /// Define a fractional setting limited to `min..=max`. The default
    /// is clamped into the range; reversed bounds are swapped, and a NaN
    /// or infinite bound or default is taken as 0.
    pub fn define_float(&mut self, key: &str, default: f64, min: f64, max: f64) -> &mut Self {
        let finite = |value: f64| if value.is_finite() { value } else { 0.0 };
        let (min, max) = (finite(min).min(finite(max)), finite(min).max(finite(max)));
        self.define_slot(
            key,
            Setting::Float(finite(default).clamp(min, max)),
            Constraint::FloatRange(min, max),
        )
    }

    /// Define a text setting limited to `choices`. A default that is not
    /// among them is replaced by the first choice.
    pub fn define_choice(&mut self, key: &str, default: &str, choices: &[&str]) -> &mut Self {
        let default = if choices.contains(&default) {
            default
        } else {
            choices.first().copied().unwrap_or(default)
        };
        self.define_slot(
            key,
            Setting::Text(default.to_owned()),
            Constraint::Choices(choices.iter().map(|&choice| choice.to_owned()).collect()),
        )
    }

    fn slot(&self, key: &str) -> Result<&Slot, SaveError> {
        self.slots
            .get(key)
            .ok_or_else(|| SaveError::UnknownSetting {
                key: key.to_owned(),
            })
    }

    fn wrong_type(key: &str, slot: &Slot, used: &'static str) -> SaveError {
        SaveError::SettingType {
            key: key.to_owned(),
            defined: slot.value.type_name(),
            used,
        }
    }

    /// The current value of `key`, whatever its type.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Setting> {
        self.slots.get(key).map(|slot| &slot.value)
    }

    /// The default `key` was defined with.
    #[must_use]
    pub fn default_of(&self, key: &str) -> Option<&Setting> {
        self.slots.get(key).map(|slot| &slot.default)
    }

    /// Every defined key, sorted.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.slots.keys().map(String::as_str)
    }

    /// The boolean setting `key`.
    ///
    /// # Errors
    ///
    /// [`SaveError::UnknownSetting`] and [`SaveError::SettingType`].
    pub fn bool(&self, key: &str) -> Result<bool, SaveError> {
        let slot = self.slot(key)?;
        match slot.value {
            Setting::Bool(value) => Ok(value),
            _ => Err(Self::wrong_type(key, slot, "a boolean")),
        }
    }

    /// The whole-number setting `key`.
    ///
    /// # Errors
    ///
    /// [`SaveError::UnknownSetting`] and [`SaveError::SettingType`].
    pub fn int(&self, key: &str) -> Result<i64, SaveError> {
        let slot = self.slot(key)?;
        match slot.value {
            Setting::Int(value) => Ok(value),
            _ => Err(Self::wrong_type(key, slot, "a whole number")),
        }
    }

    /// The fractional setting `key`.
    ///
    /// # Errors
    ///
    /// [`SaveError::UnknownSetting`] and [`SaveError::SettingType`].
    pub fn float(&self, key: &str) -> Result<f64, SaveError> {
        let slot = self.slot(key)?;
        match slot.value {
            Setting::Float(value) => Ok(value),
            _ => Err(Self::wrong_type(key, slot, "a number")),
        }
    }

    /// The text setting `key`.
    ///
    /// # Errors
    ///
    /// [`SaveError::UnknownSetting`] and [`SaveError::SettingType`].
    pub fn text(&self, key: &str) -> Result<&str, SaveError> {
        let slot = self.slot(key)?;
        match &slot.value {
            Setting::Text(value) => Ok(value),
            _ => Err(Self::wrong_type(key, slot, "text")),
        }
    }

    /// `value` as the definition of `slot` accepts it, or the reason it
    /// does not. A whole number is accepted for a fractional setting.
    fn admit(key: &str, slot: &Slot, value: Setting) -> Result<Setting, SaveError> {
        let out_of_range = || SaveError::SettingRange {
            key: key.to_owned(),
        };
        let value = match (&slot.default, value) {
            // Exact for every whole number a settings file would hold.
            #[expect(clippy::cast_precision_loss, reason = "nearest double is the intent")]
            (Setting::Float(_), Setting::Int(whole)) => Setting::Float(whole as f64),
            (_, value) => value,
        };
        if core::mem::discriminant(&slot.default) != core::mem::discriminant(&value) {
            return Err(Self::wrong_type(key, slot, value.type_name()));
        }
        let allowed = match (&slot.constraint, &value) {
            (_, Setting::Float(number)) if !number.is_finite() => false,
            (Constraint::IntRange(min, max), Setting::Int(number)) => (min..=max).contains(&number),
            (Constraint::FloatRange(min, max), Setting::Float(number)) => {
                (min..=max).contains(&number)
            }
            (Constraint::Choices(choices), Setting::Text(text)) => choices.contains(text),
            _ => true,
        };
        if allowed {
            Ok(value)
        } else {
            Err(out_of_range())
        }
    }

    /// Store an admitted value; answers whether it differed.
    fn store(&mut self, key: &str, value: Setting) -> bool {
        let Some(slot) = self.slots.get_mut(key).filter(|slot| slot.value != value) else {
            return false;
        };
        slot.value = value;
        self.revision += 1;
        self.changed.insert(key.to_owned());
        for (_, listener) in &mut self.listeners {
            listener(key, &slot.value);
        }
        true
    }

    /// Set `key` to `value`. Answers whether the value changed; setting
    /// a value equal to the current one notifies nobody.
    ///
    /// # Errors
    ///
    /// [`SaveError::UnknownSetting`], [`SaveError::SettingType`] for a
    /// value of another type than the definition's, and
    /// [`SaveError::SettingRange`] for one outside its range or choices.
    /// The setting is unchanged on any error.
    pub fn set(&mut self, key: &str, value: impl Into<Setting>) -> Result<bool, SaveError> {
        let value = Self::admit(key, self.slot(key)?, value.into())?;
        Ok(self.store(key, value))
    }

    /// Set `key` back to its default. Answers whether the value changed.
    ///
    /// # Errors
    ///
    /// [`SaveError::UnknownSetting`].
    pub fn reset(&mut self, key: &str) -> Result<bool, SaveError> {
        let default = self.slot(key)?.default.clone();
        Ok(self.store(key, default))
    }

    /// Set every setting back to its default.
    pub fn reset_all(&mut self) {
        let defaults: Vec<(String, Setting)> = self
            .slots
            .iter()
            .map(|(key, slot)| (key.clone(), slot.default.clone()))
            .collect();
        for (key, default) in defaults {
            self.store(&key, default);
        }
    }

    /// A counter that goes up by one every time any setting changes.
    /// Compare it with a remembered value to learn whether anything did.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// The keys that changed since this was last called, sorted.
    pub fn take_changes(&mut self) -> Vec<String> {
        core::mem::take(&mut self.changed).into_iter().collect()
    }

    /// Call `listener` with the key and the new value every time a
    /// setting changes.
    pub fn subscribe(
        &mut self,
        listener: impl FnMut(&str, &Setting) + Send + Sync + 'static,
    ) -> ListenerId {
        let id = ListenerId(self.next_listener);
        self.next_listener += 1;
        self.listeners.push((id, Box::new(listener)));
        id
    }

    /// Stop calling the listener `id` names. Answers whether there was
    /// one.
    pub fn unsubscribe(&mut self, id: ListenerId) -> bool {
        let before = self.listeners.len();
        self.listeners.retain(|(listener, _)| *listener != id);
        self.listeners.len() != before
    }

    /// The settings as a JSON object: one member per setting plus any
    /// unknown members a loaded file carried, keys sorted, indented.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut members: Vec<(String, Tree)> = self
            .unknown
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        members.extend(
            self.slots
                .iter()
                .map(|(key, slot)| (key.clone(), slot.value.to_tree())),
        );
        Tree::Object(members).to_pretty()
    }

    /// Take values from a JSON object (comments and trailing commas
    /// allowed).
    ///
    /// # Errors
    ///
    /// [`SaveError::SettingsFormat`] if the bytes are not a JSON object.
    /// Problems with individual members are not errors: they are listed
    /// in the report. That includes a number written too large for a
    /// double (`1e400`): its member is invalid and every other member
    /// still applies. An unknown member holding such a number cannot be
    /// kept, so it is listed as invalid and not written back.
    pub fn apply_json(&mut self, bytes: &[u8]) -> Result<LoadReport, SaveError> {
        let members =
            parse_members(bytes).map_err(|message| SaveError::SettingsFormat { message })?;
        let mut report = LoadReport::default();
        for (key, member) in members {
            let Some(member) = member else {
                report.invalid.push(key);
                continue;
            };
            let Some(slot) = self.slots.get(&key) else {
                report.unknown.push(key.clone());
                self.unknown.insert(key, member);
                continue;
            };
            match setting_from(&member).map(|value| Self::admit(&key, slot, value)) {
                Some(Ok(value)) => {
                    self.store(&key, value);
                    report.applied += 1;
                }
                _ => report.invalid.push(key),
            }
        }
        report.unknown.sort_unstable();
        report.unknown.dedup();
        report.invalid.sort_unstable();
        report.invalid.dedup();
        Ok(report)
    }

    /// Write the settings to `path`, atomically, keeping the previous
    /// file as `path.bak1` when it is a JSON object (a damaged file is
    /// replaced without pushing the good backup out). A complete
    /// temporary an interrupted save left is first moved into place
    /// when the file itself is missing or damaged, so it survives as the
    /// backup.
    ///
    /// # Errors
    ///
    /// [`SaveError::Fs`].
    pub fn save(&self, path: &Path) -> Result<(), SaveError> {
        AtomicFile::new(path, 1).write_keeping_valid(self.to_json().as_bytes(), MAX_FILE, |bytes| {
            parse_members(bytes).is_ok()
        })
    }

    /// Read settings from `path`: the file itself when it is a JSON
    /// object (even beside a temporary an interrupted save left), else
    /// such a temporary, else its backup. A file that does not exist is
    /// not an error: every setting keeps its current value and the
    /// report is empty.
    ///
    /// # Errors
    ///
    /// [`SaveError::NoValidCopy`] if the file exists and neither it nor
    /// its backup is a JSON object, and [`SaveError::Fs`].
    pub fn load(&mut self, path: &Path) -> Result<LoadReport, SaveError> {
        let file = AtomicFile::new(path, 1);
        match file.load(MAX_FILE, |bytes| parse_members(bytes).is_ok()) {
            Ok(loaded) => self.apply_json(&loaded.bytes),
            Err(SaveError::Missing { .. }) => Ok(LoadReport::default()),
            Err(error) => Err(error),
        }
    }
}

/// The setting a JSON value spells, if it is a scalar a setting can be.
fn setting_from(member: &Tree) -> Option<Setting> {
    match member {
        Tree::Bool(value) => Some(Setting::Bool(*value)),
        Tree::Number(Number::Float(value)) => Some(Setting::Float(*value)),
        Tree::Number(_) => member.as_i64().map(Setting::Int),
        Tree::String(value) => Some(Setting::Text(value.clone())),
        _ => None,
    }
}

/// Parse `bytes` as a JSON object (comments and trailing commas
/// allowed), or say why they are not one. Each member is converted on
/// its own: one whose value cannot be held — a number too large for a
/// double — is `None`, and the others are still read.
fn parse_members(bytes: &[u8]) -> Result<Vec<(String, Option<Tree>)>, String> {
    let strict = relaxed::to_strict(bytes).map_err(|error| error.to_string())?;
    let json = Json::parse(&strict).map_err(|error| error.to_string())?;
    let root = json.root();
    if root.kind() != Kind::Object {
        return Err(format!("expected an object, found {}", root.kind()));
    }
    let mut members = Vec::new();
    for (name, value) in root.entries().map_err(|error| error.to_string())? {
        members.push((name.decode(), Tree::from_value(value).ok()));
    }
    Ok(members)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atomic::testing::Scratch;
    use renew_platform::fs;
    use std::sync::{Arc, Mutex};

    fn defined() -> Settings {
        let mut settings = Settings::new();
        settings
            .define("video.vsync", true)
            .define_int("video.width", 1280, 320, 7680)
            .define_float("audio.volume", 0.8, 0.0, 1.0)
            .define_choice("language", "en", &["en", "tr", "de"])
            .define("player.name", "");
        settings
    }

    #[test]
    fn values_are_typed_ranged_and_announce_their_changes() {
        let mut settings = defined();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let listener = settings.subscribe(move |key, value| {
            log.lock().unwrap().push((key.to_owned(), value.clone()));
        });

        assert_eq!(settings.int("video.width").unwrap(), 1280);
        assert!(settings.set("video.width", 1920_i64).unwrap());
        assert!(
            !settings.set("video.width", 1920_i64).unwrap(),
            "no change, no notice"
        );
        assert!(
            settings.set("audio.volume", 1_i64).unwrap(),
            "a whole number is a number"
        );
        assert!(settings.set("language", "tr").unwrap());
        assert_eq!(settings.revision(), 3);
        assert_eq!(
            settings.take_changes(),
            ["audio.volume", "language", "video.width"]
        );
        assert_eq!(settings.take_changes(), Vec::<String>::new());
        assert_eq!(seen.lock().unwrap().len(), 3);
        assert_eq!(
            seen.lock().unwrap()[0],
            ("video.width".to_owned(), Setting::Int(1920))
        );

        assert!(matches!(
            settings.set("video.width", 100_000_i64),
            Err(SaveError::SettingRange { .. })
        ));
        assert!(matches!(
            settings.set("audio.volume", f64::NAN),
            Err(SaveError::SettingRange { .. })
        ));
        assert!(matches!(
            settings.set("language", "xx"),
            Err(SaveError::SettingRange { .. })
        ));
        assert!(matches!(
            settings.set("video.vsync", 1_i64),
            Err(SaveError::SettingType { .. })
        ));
        assert!(matches!(
            settings.set("nothing", true),
            Err(SaveError::UnknownSetting { .. })
        ));
        assert!(matches!(
            settings.bool("video.width"),
            Err(SaveError::SettingType { .. })
        ));
        assert_eq!(settings.revision(), 3, "a refused value changes nothing");

        assert!(settings.unsubscribe(listener));
        assert!(settings.reset("language").unwrap());
        settings.reset_all();
        assert_eq!(settings.text("language").unwrap(), "en");
        assert_eq!(settings.int("video.width").unwrap(), 1280);
        assert_eq!(
            seen.lock().unwrap().len(),
            3,
            "an unsubscribed listener hears nothing"
        );
    }

    #[test]
    fn settings_persist_as_json_and_survive_a_damaged_file() {
        let scratch = Scratch::new("settings");
        let path = scratch.0.join("config/settings.json");
        let mut settings = defined();
        assert_eq!(settings.load(&path).unwrap(), LoadReport::default());

        settings.set("video.width", 2560_i64).unwrap();
        settings.set("player.name", "Çağla \"İ\"").unwrap();
        settings.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "{\n  \"audio.volume\": 0.8,\n  \"language\": \"en\",\n  \"player.name\": \"Çağla \\\"İ\\\"\",\n  \"video.vsync\": true,\n  \"video.width\": 2560\n}\n"
        );

        let mut fresh = defined();
        let report = fresh.load(&path).unwrap();
        assert_eq!(
            (report.applied, report.unknown.len(), report.invalid.len()),
            (5, 0, 0)
        );
        assert_eq!(fresh.int("video.width").unwrap(), 2560);
        assert_eq!(fresh.text("player.name").unwrap(), "Çağla \"İ\"");
        assert_eq!(fresh.take_changes(), ["player.name", "video.width"]);

        // A second save keeps the first as a backup; damage to the file
        // falls back to it.
        settings.set("video.width", 800_i64).unwrap();
        settings.save(&path).unwrap();
        fs::write(&path, b"{ \"video.width\": 8").unwrap();
        let mut recovered = defined();
        recovered.load(&path).unwrap();
        assert_eq!(recovered.int("video.width").unwrap(), 2560);
        fs::write(&fs::sibling_with_suffix(&path, ".bak1"), b"[]").unwrap();
        assert!(matches!(
            defined().load(&path),
            Err(SaveError::NoValidCopy { .. })
        ));
    }

    #[test]
    fn a_hand_edited_file_beats_a_temporary_an_interrupted_save_left() {
        let scratch = Scratch::new("settings-stale");
        let path = scratch.0.join("settings.json");
        let temporary = fs::sibling_with_suffix(&path, ".tmp");
        let backup = fs::sibling_with_suffix(&path, ".bak1");
        let mut settings = defined();
        settings.save(&path).unwrap();
        // The reviewer's state: a stale temporary at width 1280 and a
        // primary edited by hand to 1920 afterwards.
        fs::write(&temporary, settings.to_json().as_bytes()).unwrap();
        settings.set("video.width", 1920_i64).unwrap();
        fs::write(&path, settings.to_json().as_bytes()).unwrap();
        let mut loaded = defined();
        loaded.load(&path).unwrap();
        assert_eq!(loaded.int("video.width").unwrap(), 1920);
        // The next save keeps the edit and the stale temporary is gone.
        loaded.set("audio.volume", 0.5).unwrap();
        loaded.save(&path).unwrap();
        let mut again = defined();
        again.load(&path).unwrap();
        assert_eq!(again.int("video.width").unwrap(), 1920);
        assert!(fs::read_to_string(&backup).unwrap().contains("1920"));
        assert!(!fs::is_file(&temporary));

        // The round-1 state: no primary, a whole temporary (width 2000),
        // an older backup. The save keeps the temporary as the backup.
        loaded.set("video.width", 2000_i64).unwrap();
        fs::write(&temporary, loaded.to_json().as_bytes()).unwrap();
        fs::remove_file(&path).unwrap();
        let mut recovered = defined();
        recovered.load(&path).unwrap();
        assert_eq!(recovered.int("video.width").unwrap(), 2000);
        recovered.set("video.width", 2100_i64).unwrap();
        recovered.save(&path).unwrap();
        assert!(fs::read_to_string(&backup).unwrap().contains("2000"));
        assert!(fs::read_to_string(&path).unwrap().contains("2100"));
    }

    #[test]
    fn hand_edited_files_are_read_forgivingly_and_reported() {
        let mut settings = defined();
        let report = settings
            .apply_json(
                br#"{
                  // edited by hand
                  "video.width": 99999,      /* out of range */
                  "video.vsync": "yes",      // wrong type
                  "audio.volume": 1,
                  "language": "de",
                  "future.option": {"a": [1, 2]},
                }"#,
            )
            .unwrap();
        assert_eq!(report.applied, 2);
        assert_eq!(report.invalid, ["video.vsync", "video.width"]);
        assert_eq!(report.unknown, ["future.option"]);
        assert_eq!(
            settings.int("video.width").unwrap(),
            1280,
            "the default is kept"
        );
        assert_eq!(settings.text("language").unwrap(), "de");
        assert!((settings.float("audio.volume").unwrap() - 1.0).abs() < f64::EPSILON);
        // The unknown member is written back untouched.
        assert!(
            settings
                .to_json()
                .contains("\"future.option\": {\n    \"a\": [\n      1,\n      2\n    ]\n  }")
        );

        // A setting defined after the file was read takes the value the
        // file had for it, if the definition allows that value.
        let mut late = Settings::new();
        let report = late
            .apply_json(br#"{"net.port": 7777, "net.name": 5, "net.rate": 999}"#)
            .unwrap();
        assert_eq!(report.unknown.len(), 3);
        late.define_int("net.port", 4000, 1024, 65_535)
            .define("net.name", "host")
            .define_int("net.rate", 30, 10, 120);
        assert_eq!(late.int("net.port").unwrap(), 7777);
        assert_eq!(
            late.text("net.name").unwrap(),
            "host",
            "wrong type: the default"
        );
        assert_eq!(
            late.int("net.rate").unwrap(),
            30,
            "out of range: the default"
        );
        assert_eq!(
            late.to_json(),
            "{\n  \"net.name\": \"host\",\n  \"net.port\": 7777,\n  \"net.rate\": 30\n}\n"
        );

        assert!(matches!(
            settings.apply_json(b"[1, 2]"),
            Err(SaveError::SettingsFormat { .. })
        ));
        // A number too large for a double spoils its own member only.
        let mut hostile = defined();
        let report = hostile
            .apply_json(br#"{"audio.volume": 1e400, "video.width": 1920, "future.big": -1e999}"#)
            .unwrap();
        assert_eq!(report.applied, 1);
        assert_eq!(report.invalid, ["audio.volume", "future.big"]);
        assert_eq!(hostile.int("video.width").unwrap(), 1920);
        assert!((hostile.float("audio.volume").unwrap() - 0.8).abs() < f64::EPSILON);
        assert!(!hostile.to_json().contains("future.big"));
        assert!(matches!(
            settings.apply_json(b"{\"a\": }"),
            Err(SaveError::SettingsFormat { .. })
        ));
    }

    #[test]
    fn lookups_defaults_keys_and_wrong_typed_reads() {
        let mut settings = defined();
        settings.set("video.width", 640_i64).unwrap();
        assert_eq!(settings.get("video.width"), Some(&Setting::Int(640)));
        assert_eq!(
            settings.default_of("video.width"),
            Some(&Setting::Int(1280))
        );
        assert_eq!(settings.get("nothing"), None);
        assert_eq!(settings.default_of("nothing"), None);
        assert_eq!(
            settings.keys().collect::<Vec<_>>(),
            [
                "audio.volume",
                "language",
                "player.name",
                "video.vsync",
                "video.width"
            ]
        );
        let message = |result: Result<(), SaveError>| result.unwrap_err().to_string();
        assert_eq!(
            message(settings.int("audio.volume").map(drop)),
            "setting \"audio.volume\" is a number, not a whole number"
        );
        assert_eq!(
            message(settings.float("video.vsync").map(drop)),
            "setting \"video.vsync\" is a boolean, not a number"
        );
        assert_eq!(
            message(settings.text("video.width").map(drop)),
            "setting \"video.width\" is a whole number, not text"
        );
        assert_eq!(
            message(settings.bool("player.name").map(drop)),
            "setting \"player.name\" is text, not a boolean"
        );
    }

    #[test]
    fn non_finite_defaults_and_unlisted_choice_defaults_are_repaired() {
        let mut settings = Settings::new();
        settings
            .define("ratio", f64::NAN)
            .define_choice("mode", "weird", &["a", "b"])
            .define_choice("empty", "kept", &[]);
        assert_eq!(
            settings.float("ratio").unwrap().to_bits(),
            0.0_f64.to_bits()
        );
        assert_eq!(settings.text("mode").unwrap(), "a");
        assert_eq!(settings.text("empty").unwrap(), "kept");
    }

    #[test]
    fn debug_summarises_without_dumping_listeners() {
        let mut settings = defined();
        settings.subscribe(|_, _| {});
        let text = format!("{settings:?}");
        assert!(text.starts_with("Settings {"));
        assert!(text.contains("listeners: 1"));
    }

    #[test]
    fn members_that_are_not_scalars_are_invalid() {
        let mut settings = defined();
        let report = settings
            .apply_json(br#"{"language": null, "video.width": [1], "player.name": "Ada"}"#)
            .unwrap();
        assert_eq!(report.applied, 1);
        assert_eq!(report.invalid, ["language", "video.width"]);
        assert_eq!(settings.text("language").unwrap(), "en");
    }
}
