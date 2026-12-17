//! Typed reads for configuration, with errors that say where.
//!
//! The reader's own refusals carry a byte offset, which is the right
//! thing for a tool and the wrong thing for a person who edited a
//! settings file: they want to hear `/video/width: expected a number,
//! found a string`. A [`Cursor`] is a [`Value`] together with the JSON
//! Pointer that reached it, and every error it produces carries that
//! path.
//!
//! ```
//! use renew_json::{Json, access::Cursor};
//!
//! let doc = Json::parse(br#"{"video": {"width": 1280, "vsync": "yes"}}"#)?;
//! let video = Cursor::root(doc.root()).field("video")?;
//! assert_eq!(video.field("width")?.u32()?, 1280);
//! assert_eq!(video.u32_or("height", 720)?, 720);
//! let error = video.field("vsync")?.bool().unwrap_err();
//! assert_eq!(error.to_string(), "/video/vsync: expected a boolean, found a string");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! Building the path allocates, which is the right trade for
//! configuration read once at start-up and the wrong one for a hot loop:
//! walk bulk data with [`Value`] directly.

use crate::{JsonError, JsonErrorKind, Kind, Value, pointer};
use core::fmt;

/// What was wrong with the value at an [`AccessError`]'s path.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AccessErrorKind {
    /// The member or element is not there.
    Missing,
    /// The value is of the wrong kind.
    WrongKind {
        /// What the caller asked for.
        wanted: Kind,
        /// What the document has.
        found: Kind,
    },
    /// A number lies outside the range the caller allows.
    OutOfRange {
        /// The allowed range, in words (`"0 to 100"`).
        allowed: String,
    },
    /// A string is not one of the spellings the caller allows.
    NotOneOf {
        /// The allowed spellings, comma separated.
        allowed: String,
    },
    /// Any other refusal from the reader (a fractional value where a
    /// whole number was asked for, a number too large for its type).
    Json(JsonErrorKind),
}

/// A typed read that failed, and the JSON Pointer of the value it failed
/// at (`""` is the document itself).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessError {
    /// Where in the document, as a JSON Pointer.
    pub path: String,
    /// What was wrong there.
    pub kind: AccessErrorKind,
}

impl fmt::Display for AccessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            f.write_str("the document")?;
        } else {
            f.write_str(&self.path)?;
        }
        match &self.kind {
            AccessErrorKind::Missing => f.write_str(": missing"),
            AccessErrorKind::WrongKind { wanted, found } => {
                write!(f, ": expected {wanted}, found {found}")
            }
            AccessErrorKind::OutOfRange { allowed } => {
                write!(f, ": out of range, allowed is {allowed}")
            }
            AccessErrorKind::NotOneOf { allowed } => write!(f, ": must be one of {allowed}"),
            AccessErrorKind::Json(kind) => write!(f, ": {kind}"),
        }
    }
}

impl core::error::Error for AccessError {}

/// A value in a parsed document, and the path that reached it.
#[derive(Clone, Debug)]
pub struct Cursor<'a> {
    value: Value<'a>,
    path: String,
}

impl<'a> Cursor<'a> {
    /// A cursor on `value`, treating it as the top of the document.
    #[must_use]
    pub const fn root(value: Value<'a>) -> Self {
        Self {
            value,
            path: String::new(),
        }
    }

    /// The JSON Pointer of this value (`""` for the root).
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The value itself, for anything this type has no method for.
    #[must_use]
    pub const fn value(&self) -> Value<'a> {
        self.value
    }

    /// What this value is.
    #[must_use]
    pub fn kind(&self) -> Kind {
        self.value.kind()
    }

    fn error(&self, kind: AccessErrorKind) -> AccessError {
        AccessError {
            path: self.path.clone(),
            kind,
        }
    }

    fn refusal(&self, error: &JsonError) -> AccessError {
        self.error(match error.kind() {
            JsonErrorKind::NotThisKind { wanted, found } => AccessErrorKind::WrongKind {
                wanted: *wanted,
                found: *found,
            },
            other => AccessErrorKind::Json(other.clone()),
        })
    }

    fn expect_kind(&self, wanted: Kind) -> Result<(), AccessError> {
        let found = self.value.kind();
        if found == wanted {
            Ok(())
        } else {
            Err(self.error(AccessErrorKind::WrongKind { wanted, found }))
        }
    }

    fn child(&self, name: &str, value: Value<'a>) -> Self {
        let mut path = self.path.clone();
        pointer::push_token(&mut path, name);
        Self { value, path }
    }

    /// The member called `key`.
    ///
    /// # Errors
    ///
    /// [`AccessErrorKind::WrongKind`] if this is not an object, and
    /// [`AccessErrorKind::Missing`] — at the member's own path — if it
    /// has no such member.
    pub fn field(&self, key: &str) -> Result<Self, AccessError> {
        self.expect_kind(Kind::Object)?;
        if let Some(value) = self.value.get(key) {
            return Ok(self.child(key, value));
        }
        let mut path = self.path.clone();
        pointer::push_token(&mut path, key);
        Err(AccessError {
            path,
            kind: AccessErrorKind::Missing,
        })
    }

    /// The member called `key`, or `None` if it is absent or `null` —
    /// the two ways a document says "use the default". Also `None` when
    /// this value is not an object at all; the `*_or` readers refuse
    /// that case with a wrong-kind error instead.
    #[must_use]
    pub fn opt(&self, key: &str) -> Option<Self> {
        self.value
            .get(key)
            .filter(|value| !value.is_null())
            .map(|value| self.child(key, value))
    }

    /// [`opt`](Self::opt) for a value that must be an object: absent or
    /// `null` is `Ok(None)`, a value that is not an object is an error.
    fn member(&self, key: &str) -> Result<Option<Self>, AccessError> {
        self.expect_kind(Kind::Object)?;
        Ok(self.opt(key))
    }

    /// The value a JSON Pointer names, relative to this one.
    ///
    /// # Errors
    ///
    /// [`AccessErrorKind::Missing`], at the full path asked for, if the
    /// pointer names nothing.
    pub fn at(&self, pointer: &str) -> Result<Self, AccessError> {
        let mut path = self.path.clone();
        path.push_str(pointer);
        match pointer::lookup(self.value, pointer) {
            Some(value) => Ok(Self { value, path }),
            None => Err(AccessError {
                path,
                kind: AccessErrorKind::Missing,
            }),
        }
    }

    /// This value as a boolean.
    ///
    /// # Errors
    ///
    /// [`AccessErrorKind::WrongKind`] if it is not one.
    pub fn bool(&self) -> Result<bool, AccessError> {
        self.value.as_bool().map_err(|error| self.refusal(&error))
    }

    /// This value as an unsigned 32-bit whole number.
    ///
    /// # Errors
    ///
    /// [`AccessErrorKind::WrongKind`] if it is not a number, and
    /// [`AccessErrorKind::Json`] if it has a fraction or does not fit.
    pub fn u32(&self) -> Result<u32, AccessError> {
        self.value.as_u32().map_err(|error| self.refusal(&error))
    }

    /// This value as an unsigned 64-bit whole number.
    ///
    /// # Errors
    ///
    /// As [`u32`](Self::u32).
    pub fn u64(&self) -> Result<u64, AccessError> {
        self.value.as_u64().map_err(|error| self.refusal(&error))
    }

    /// This value as a signed 64-bit whole number.
    ///
    /// # Errors
    ///
    /// As [`u32`](Self::u32).
    pub fn i64(&self) -> Result<i64, AccessError> {
        self.value.as_i64().map_err(|error| self.refusal(&error))
    }

    /// This value as a signed 32-bit whole number.
    ///
    /// # Errors
    ///
    /// As [`u32`](Self::u32), with [`AccessErrorKind::OutOfRange`] for a
    /// whole number that does not fit 32 bits.
    pub fn i32(&self) -> Result<i32, AccessError> {
        let wide = self.i64()?;
        i32::try_from(wide).map_err(|_| {
            self.error(AccessErrorKind::OutOfRange {
                allowed: format!("{} to {}", i32::MIN, i32::MAX),
            })
        })
    }

    /// This value as a double.
    ///
    /// # Errors
    ///
    /// [`AccessErrorKind::WrongKind`] if it is not a number, and
    /// [`AccessErrorKind::Json`] if it is too large for a double.
    pub fn f64(&self) -> Result<f64, AccessError> {
        self.value.as_f64().map_err(|error| self.refusal(&error))
    }

    /// This value as a single.
    ///
    /// # Errors
    ///
    /// As [`f64`](Self::f64).
    pub fn f32(&self) -> Result<f32, AccessError> {
        self.value.as_f32().map_err(|error| self.refusal(&error))
    }

    /// This value as a decoded string.
    ///
    /// # Errors
    ///
    /// [`AccessErrorKind::WrongKind`] if it is not a string.
    pub fn string(&self) -> Result<String, AccessError> {
        self.value
            .as_str()
            .map(crate::Str::decode)
            .map_err(|error| self.refusal(&error))
    }

    /// This string's position in `allowed` — the way to read an
    /// enumeration written by name.
    ///
    /// # Errors
    ///
    /// [`AccessErrorKind::WrongKind`] if it is not a string, and
    /// [`AccessErrorKind::NotOneOf`] listing the spellings if it is none
    /// of them.
    pub fn str_in(&self, allowed: &[&str]) -> Result<usize, AccessError> {
        let text = self.value.as_str().map_err(|error| self.refusal(&error))?;
        allowed
            .iter()
            .position(|candidate| text.eq_str(candidate))
            .ok_or_else(|| {
                self.error(AccessErrorKind::NotOneOf {
                    allowed: allowed.join(", "),
                })
            })
    }

    /// This value as a whole number within `min..=max`.
    ///
    /// # Errors
    ///
    /// As [`u64`](Self::u64), with [`AccessErrorKind::OutOfRange`]
    /// outside the range.
    pub fn u64_in(&self, min: u64, max: u64) -> Result<u64, AccessError> {
        let value = self.u64()?;
        if (min..=max).contains(&value) {
            Ok(value)
        } else {
            Err(self.error(AccessErrorKind::OutOfRange {
                allowed: format!("{min} to {max}"),
            }))
        }
    }

    /// This value as a signed whole number within `min..=max`.
    ///
    /// # Errors
    ///
    /// As [`i64`](Self::i64), with [`AccessErrorKind::OutOfRange`]
    /// outside the range.
    pub fn i64_in(&self, min: i64, max: i64) -> Result<i64, AccessError> {
        let value = self.i64()?;
        if (min..=max).contains(&value) {
            Ok(value)
        } else {
            Err(self.error(AccessErrorKind::OutOfRange {
                allowed: format!("{min} to {max}"),
            }))
        }
    }

    /// This value as a double within `min..=max`.
    ///
    /// # Errors
    ///
    /// As [`f64`](Self::f64), with [`AccessErrorKind::OutOfRange`]
    /// outside the range.
    pub fn f64_in(&self, min: f64, max: f64) -> Result<f64, AccessError> {
        let value = self.f64()?;
        if (min..=max).contains(&value) {
            Ok(value)
        } else {
            Err(self.error(AccessErrorKind::OutOfRange {
                allowed: format!("{min} to {max}"),
            }))
        }
    }

    /// The elements of an array, each with its own path.
    ///
    /// # Errors
    ///
    /// [`AccessErrorKind::WrongKind`] if this is not an array.
    pub fn items(&self) -> Result<Vec<Self>, AccessError> {
        let elements = self
            .value
            .elements()
            .map_err(|error| self.refusal(&error))?;
        Ok(elements
            .enumerate()
            .map(|(index, value)| Self {
                value,
                path: format!("{}/{index}", self.path),
            })
            .collect())
    }

    /// The members of an object, in document order, each with its own
    /// path.
    ///
    /// # Errors
    ///
    /// [`AccessErrorKind::WrongKind`] if this is not an object.
    pub fn members(&self) -> Result<Vec<(String, Self)>, AccessError> {
        self.expect_kind(Kind::Object)?;
        let entries = self.value.entries().map_err(|error| self.refusal(&error))?;
        Ok(entries
            .map(|(name, value)| {
                let name = name.decode();
                let cursor = self.child(&name, value);
                (name, cursor)
            })
            .collect())
    }

    /// Member `key` as a boolean, or `default` if it is absent or
    /// `null`.
    ///
    /// # Errors
    ///
    /// [`AccessErrorKind::WrongKind`] if this value is not an object, and
    /// as [`bool`](Self::bool) when the member is present.
    pub fn bool_or(&self, key: &str, default: bool) -> Result<bool, AccessError> {
        self.member(key)?
            .map_or(Ok(default), |cursor| cursor.bool())
    }

    /// Member `key` as a `u32`, or `default` if it is absent or `null`.
    ///
    /// # Errors
    ///
    /// [`AccessErrorKind::WrongKind`] if this value is not an object, and
    /// as [`u32`](Self::u32) when the member is present.
    pub fn u32_or(&self, key: &str, default: u32) -> Result<u32, AccessError> {
        self.member(key)?.map_or(Ok(default), |cursor| cursor.u32())
    }

    /// Member `key` as an `i64`, or `default` if it is absent or `null`.
    ///
    /// # Errors
    ///
    /// [`AccessErrorKind::WrongKind`] if this value is not an object, and
    /// as [`i64`](Self::i64) when the member is present.
    pub fn i64_or(&self, key: &str, default: i64) -> Result<i64, AccessError> {
        self.member(key)?.map_or(Ok(default), |cursor| cursor.i64())
    }

    /// Member `key` as an `f32`, or `default` if it is absent or `null`.
    ///
    /// # Errors
    ///
    /// [`AccessErrorKind::WrongKind`] if this value is not an object, and
    /// as [`f32`](Self::f32) when the member is present.
    pub fn f32_or(&self, key: &str, default: f32) -> Result<f32, AccessError> {
        self.member(key)?.map_or(Ok(default), |cursor| cursor.f32())
    }

    /// Member `key` as an `f64`, or `default` if it is absent or `null`.
    ///
    /// # Errors
    ///
    /// [`AccessErrorKind::WrongKind`] if this value is not an object, and
    /// as [`f64`](Self::f64) when the member is present.
    pub fn f64_or(&self, key: &str, default: f64) -> Result<f64, AccessError> {
        self.member(key)?.map_or(Ok(default), |cursor| cursor.f64())
    }

    /// Member `key` as a string, or `default` if it is absent or `null`.
    ///
    /// # Errors
    ///
    /// [`AccessErrorKind::WrongKind`] if this value is not an object, and
    /// as [`string`](Self::string) when the member is present.
    pub fn string_or(&self, key: &str, default: &str) -> Result<String, AccessError> {
        self.member(key)?
            .map_or_else(|| Ok(default.to_owned()), |cursor| cursor.string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Json;

    #[test]
    fn typed_reads_succeed_and_failures_carry_the_path() {
        let doc = Json::parse(
            r#"{"video": {"width": 1280, "scale": 1.5, "mode": "windowed", "vsync": null,
                 "modes": [{"w": 640}, {"w": "wide"}], "a/b": -7}, "name": "café"}"#
                .as_bytes(),
        )
        .expect("a settings document");
        let root = Cursor::root(doc.root());
        let video = root.field("video").expect("video");
        assert_eq!(video.path(), "/video");
        assert_eq!(video.field("width").and_then(|c| c.u32()), Ok(1280));
        assert_eq!(video.field("scale").and_then(|c| c.f32()), Ok(1.5));
        assert_eq!(video.field("a/b").and_then(|c| c.i32()), Ok(-7));
        assert_eq!(
            root.field("name").and_then(|c| c.string()).as_deref(),
            Ok("café")
        );
        assert_eq!(
            video
                .field("mode")
                .and_then(|c| c.str_in(&["fullscreen", "windowed"])),
            Ok(1)
        );
        assert_eq!(video.bool_or("vsync", true), Ok(true), "null means default");
        assert_eq!(video.u32_or("height", 720), Ok(720));
        assert_eq!(
            video.string_or("title", "untitled").as_deref(),
            Ok("untitled")
        );
        assert_eq!(
            root.at("/video/modes/0/w").and_then(|c| c.u64_in(1, 4096)),
            Ok(640)
        );

        let text = |result: Result<u32, AccessError>| result.expect_err("a refusal").to_string();
        assert_eq!(
            text(video.field("height").and_then(|c| c.u32())),
            "/video/height: missing"
        );
        assert_eq!(
            text(video.field("mode").and_then(|c| c.u32())),
            "/video/mode: expected a number, found a string"
        );
        assert_eq!(
            text(video.field("a/b").and_then(|c| c.u32()))
                .split(':')
                .next(),
            Some("/video/a~1b")
        );
        assert_eq!(
            root.field("name")
                .and_then(|c| c.field("x"))
                .unwrap_err()
                .to_string(),
            "/name: expected an object, found a string"
        );
        let modes = video.field("modes").and_then(|c| c.items()).expect("modes");
        assert_eq!(
            text(modes[1].field("w").and_then(|c| c.u32())),
            "/video/modes/1/w: expected a number, found a string"
        );
        assert_eq!(
            video.field("width").and_then(|c| c.u64_in(0, 1000)),
            Err(AccessError {
                path: "/video/width".to_owned(),
                kind: AccessErrorKind::OutOfRange {
                    allowed: "0 to 1000".to_owned()
                }
            })
        );
        assert!(matches!(
            video.field("mode").and_then(|c| c.str_in(&["a", "b"])),
            Err(AccessError {
                kind: AccessErrorKind::NotOneOf { .. },
                ..
            })
        ));
        assert!(matches!(
            video.field("scale").and_then(|c| c.u32()),
            Err(AccessError {
                kind: AccessErrorKind::Json(JsonErrorKind::FractionalInteger),
                ..
            })
        ));
        let names: Vec<String> = video
            .members()
            .expect("an object")
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, ["width", "scale", "mode", "vsync", "modes", "a/b"]);
        assert_eq!(
            text(root.at("/video/nothing").and_then(|c| c.u32())),
            "/video/nothing: missing"
        );
    }

    #[test]
    fn a_default_is_not_taken_for_a_value_that_is_not_an_object() {
        let document = Json::parse(br#"{"video": 5, "audio": {}}"#).unwrap();
        let root = Cursor::root(document.root());
        let video = root.field("video").unwrap();
        let error = video.bool_or("vsync", true).unwrap_err();
        assert_eq!(error.path, "/video");
        assert!(matches!(error.kind, AccessErrorKind::WrongKind { .. }));
        assert!(video.u32_or("width", 1).is_err());
        assert!(video.string_or("title", "x").is_err());
        assert!(video.opt("vsync").is_none());
        let audio = root.field("audio").unwrap();
        assert_eq!(audio.f64_or("volume", 0.5), Ok(0.5));
    }
}
