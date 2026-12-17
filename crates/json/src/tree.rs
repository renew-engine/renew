//! An owned document a caller can build, edit and write.
//!
//! The reader's [`Value`] borrows the bytes it was parsed from and
//! cannot be changed. A [`Tree`] owns everything, so it is the form for
//! a document that is assembled in code, or read, adjusted and written
//! back.
//!
//! An object keeps its members in the order they were added. Writing
//! with [`KeyOrder::Sorted`] — the default for
//! [`to_compact`](Tree::to_compact) and [`to_pretty`](Tree::to_pretty) —
//! orders members by the bytes of their names instead, so the same data
//! always produces the same text whatever order it was assembled in.

use crate::relaxed::{self, RelaxedError};
use crate::write::{WriteError, WriteOptions, Writer};
use crate::{Json, JsonError, Kind, Value, pointer};
use core::fmt::Write as _;
use std::collections::BTreeMap;

/// A JSON number, kept in the widest form that is exact for it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Number {
    /// A non-negative whole number.
    UInt(u64),
    /// A negative whole number (or any whole number given as signed).
    Int(i64),
    /// Anything with a fraction or an exponent. Always finite.
    Float(f64),
}

/// An owned JSON value.
///
/// A tree built in code can nest deeper than the call stack: dropping,
/// cloning and comparing one walk it with an explicit work list, never
/// by recursion. (Writing refuses past [`crate::MAX_DEPTH`] levels, and
/// `Debug` output is meant for shallow trees.)
///
/// Because `Tree` implements [`Drop`] for that, a pattern cannot move a
/// part out of an owned tree (`if let Tree::String(s) = tree` does not
/// compile). Take parts by value with [`into_members`](Self::into_members),
/// [`into_elements`](Self::into_elements) and
/// [`into_string`](Self::into_string), or move a subtree out of a
/// borrowed one with [`take`](Self::take). Object members are found
/// by a linear scan, so [`set`](Tree::set) on an object of n members
/// costs n: for objects of many thousands of members, build the
/// `Tree::Object` vector directly.
#[derive(Debug, Default)]
pub enum Tree {
    /// `null`.
    #[default]
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// A number.
    Number(Number),
    /// A string, decoded.
    String(String),
    /// An array.
    Array(Vec<Tree>),
    /// An object: members in insertion order.
    Object(Vec<(String, Tree)>),
}

impl Tree {
    /// Whether this is an array or object with something in it.
    const fn has_children(&self) -> bool {
        match self {
            Self::Array(elements) => !elements.is_empty(),
            Self::Object(members) => !members.is_empty(),
            _ => false,
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        // Children are moved into a work list and dropped from there, so
        // a nested container is always dropped empty: the depth of the
        // call stack stays one, however deep the tree.
        let mut pending: Vec<Self> = match self {
            Self::Array(elements) if elements.iter().any(Self::has_children) => {
                core::mem::take(elements)
            }
            Self::Object(members) if members.iter().any(|(_, value)| value.has_children()) => {
                members.drain(..).map(|(_, value)| value).collect()
            }
            _ => return,
        };
        while let Some(mut tree) = pending.pop() {
            match &mut tree {
                Self::Array(elements) => pending.append(elements),
                Self::Object(members) => pending.extend(members.drain(..).map(|(_, value)| value)),
                _ => {}
            }
        }
    }
}

/// A container being cloned: the children still to copy and the copies
/// made so far.
enum CloneFrame<'a> {
    Array(core::slice::Iter<'a, Tree>, Vec<Tree>),
    Object(core::slice::Iter<'a, (String, Tree)>, Vec<(String, Tree)>),
}

impl Clone for Tree {
    fn clone(&self) -> Self {
        // Depth-first with an explicit stack of open containers.
        let mut stack: Vec<CloneFrame<'_>> = Vec::new();
        let mut next: &Self = self;
        loop {
            // A scalar is copied at once; a container opens a frame.
            let mut finished = match next {
                Self::Null => Some(Self::Null),
                Self::Bool(value) => Some(Self::Bool(*value)),
                Self::Number(value) => Some(Self::Number(*value)),
                Self::String(value) => Some(Self::String(value.clone())),
                Self::Array(elements) => {
                    stack.push(CloneFrame::Array(
                        elements.iter(),
                        Vec::with_capacity(elements.len()),
                    ));
                    None
                }
                Self::Object(members) => {
                    stack.push(CloneFrame::Object(
                        members.iter(),
                        Vec::with_capacity(members.len()),
                    ));
                    None
                }
            };
            // Hand finished copies to their parents until a container
            // has a child left to start on.
            loop {
                let Some(frame) = stack.last_mut() else {
                    return finished.unwrap_or_default();
                };
                if let Some(value) = finished.take() {
                    match frame {
                        CloneFrame::Array(_, copies) => copies.push(value),
                        CloneFrame::Object(_, copies) => {
                            if let Some(last) = copies.last_mut() {
                                last.1 = value;
                            }
                        }
                    }
                }
                let child = match frame {
                    CloneFrame::Array(rest, _) => rest.next(),
                    CloneFrame::Object(rest, copies) => rest.next().map(|(name, value)| {
                        copies.push((name.clone(), Self::Null));
                        value
                    }),
                };
                if let Some(child) = child {
                    next = child;
                    break;
                }
                finished = stack.pop().map(|frame| match frame {
                    CloneFrame::Array(_, copies) => Self::Array(copies),
                    CloneFrame::Object(_, copies) => Self::Object(copies),
                });
            }
        }
    }
}

impl PartialEq for Tree {
    /// Structural equality: same kinds, equal scalars, arrays element by
    /// element, objects member by member in order.
    fn eq(&self, other: &Self) -> bool {
        let mut pending = vec![(self, other)];
        while let Some(pair) = pending.pop() {
            match pair {
                (Self::Null, Self::Null) => {}
                (Self::Bool(a), Self::Bool(b)) if a == b => {}
                (Self::Number(a), Self::Number(b)) if a == b => {}
                (Self::String(a), Self::String(b)) if a == b => {}
                (Self::Array(a), Self::Array(b)) if a.len() == b.len() => {
                    pending.extend(a.iter().zip(b));
                }
                (Self::Object(a), Self::Object(b)) if a.len() == b.len() => {
                    for ((name_a, value_a), (name_b, value_b)) in a.iter().zip(b) {
                        if name_a != name_b {
                            return false;
                        }
                        pending.push((value_a, value_b));
                    }
                }
                _ => return false,
            }
        }
        true
    }
}

/// The order an object's members are written in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyOrder {
    /// By the UTF-8 bytes of the member names. Of members sharing a name
    /// only the last is written, which is the one a reader would take.
    #[default]
    Sorted,
    /// As they were added.
    Inserted,
}

impl Tree {
    /// Move the value out, leaving `null` in its place — how a subtree
    /// is taken by value from a tree that is only borrowed.
    #[must_use]
    pub fn take(&mut self) -> Self {
        core::mem::take(self)
    }

    /// An object's members, by value; anything else is handed back.
    ///
    /// # Errors
    ///
    /// The tree itself, unchanged, when it is not an object.
    pub fn into_members(mut self) -> Result<Vec<(String, Self)>, Self> {
        match &mut self {
            Self::Object(members) => Ok(core::mem::take(members)),
            _ => Err(self),
        }
    }

    /// An array's elements, by value; anything else is handed back.
    ///
    /// # Errors
    ///
    /// The tree itself, unchanged, when it is not an array.
    pub fn into_elements(mut self) -> Result<Vec<Self>, Self> {
        match &mut self {
            Self::Array(elements) => Ok(core::mem::take(elements)),
            _ => Err(self),
        }
    }

    /// A string's text, by value; anything else is handed back.
    ///
    /// # Errors
    ///
    /// The tree itself, unchanged, when it is not a string.
    pub fn into_string(mut self) -> Result<String, Self> {
        match &mut self {
            Self::String(text) => Ok(core::mem::take(text)),
            _ => Err(self),
        }
    }

    /// An empty object.
    #[must_use]
    pub const fn object() -> Self {
        Self::Object(Vec::new())
    }

    /// An empty array.
    #[must_use]
    pub const fn array() -> Self {
        Self::Array(Vec::new())
    }

    /// Copy a parsed value, subtree and all.
    ///
    /// A number written without a fraction or exponent becomes an exact
    /// integer when it fits 64 bits; everything else becomes a float.
    ///
    /// # Errors
    ///
    /// [`JsonErrorKind::NumberNotFinite`](crate::JsonErrorKind::NumberNotFinite)
    /// for a number too large for a double, such as `1e999`.
    pub fn from_value(value: Value<'_>) -> Result<Self, JsonError> {
        // Recursion is bounded by the reader's nesting limit.
        Ok(match value.kind() {
            Kind::Null => Self::Null,
            Kind::Bool => Self::Bool(value.as_bool()?),
            Kind::Number => Self::Number(number_from(value)?),
            Kind::String => Self::String(value.as_str()?.decode()),
            Kind::Array => {
                let mut elements = Vec::new();
                for element in value.elements()? {
                    elements.push(Self::from_value(element)?);
                }
                Self::Array(elements)
            }
            Kind::Object => {
                let mut members = Vec::new();
                for (name, member) in value.entries()? {
                    members.push((name.decode(), Self::from_value(member)?));
                }
                Self::Object(members)
            }
        })
    }

    /// Parse strict JSON into an owned tree.
    ///
    /// # Errors
    ///
    /// Any [`JsonError`] the reader reports.
    pub fn parse(bytes: &[u8]) -> Result<Self, JsonError> {
        Self::from_value(Json::parse(bytes)?.root())
    }

    /// Parse hand-written JSON — comments and trailing commas allowed —
    /// into an owned tree.
    ///
    /// # Errors
    ///
    /// [`RelaxedError`]; offsets are those of the original bytes.
    pub fn parse_relaxed(bytes: &[u8]) -> Result<Self, RelaxedError> {
        let strict = relaxed::to_strict(bytes)?;
        Self::parse(&strict).map_err(RelaxedError::Json)
    }

    /// What this value is.
    #[must_use]
    pub const fn kind(&self) -> Kind {
        match self {
            Self::Null => Kind::Null,
            Self::Bool(_) => Kind::Bool,
            Self::Number(_) => Kind::Number,
            Self::String(_) => Kind::String,
            Self::Array(_) => Kind::Array,
            Self::Object(_) => Kind::Object,
        }
    }

    /// Is this `null`?
    #[must_use]
    pub const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// Elements of an array or members of an object; zero for a scalar.
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Array(elements) => elements.len(),
            Self::Object(members) => members.len(),
            _ => 0,
        }
    }

    /// Has this container nothing in it? True for every scalar.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Set member `key` of an object, replacing an existing member of
    /// that name. A value that is not an object becomes an empty object
    /// first.
    pub fn set(&mut self, key: &str, value: impl Into<Self>) -> &mut Self {
        if !matches!(self, Self::Object(_)) {
            *self = Self::object();
        }
        if let Self::Object(members) = self {
            let value = value.into();
            match members.iter_mut().rev().find(|(name, _)| name == key) {
                Some((_, slot)) => *slot = value,
                None => members.push((key.to_owned(), value)),
            }
        }
        self
    }

    /// [`set`](Self::set), by value, for building a document in one
    /// expression.
    #[must_use]
    pub fn with(mut self, key: &str, value: impl Into<Self>) -> Self {
        self.set(key, value);
        self
    }

    /// Append an element to an array. A value that is not an array
    /// becomes an empty array first.
    pub fn push(&mut self, value: impl Into<Self>) -> &mut Self {
        if !matches!(self, Self::Array(_)) {
            *self = Self::array();
        }
        if let Self::Array(elements) = self {
            elements.push(value.into());
        }
        self
    }

    /// The member called `key`, if this is an object and it has one.
    /// With a duplicated name the last one wins, as in the reader.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Object(members) => members
                .iter()
                .rev()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    /// The member called `key`, mutably.
    #[must_use]
    pub fn get_mut(&mut self, key: &str) -> Option<&mut Self> {
        match self {
            Self::Object(members) => members
                .iter_mut()
                .rev()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    /// Remove every member called `key`; answers the last one's value.
    pub fn remove(&mut self, key: &str) -> Option<Self> {
        let Self::Object(members) = self else {
            return None;
        };
        let mut removed = None;
        let mut kept = Vec::with_capacity(members.len());
        for (name, value) in members.drain(..) {
            if name == key {
                removed = Some(value);
            } else {
                kept.push((name, value));
            }
        }
        *members = kept;
        removed
    }

    /// The element at `index`, if this is an array and it has one.
    #[must_use]
    pub fn index(&self, index: usize) -> Option<&Self> {
        match self {
            Self::Array(elements) => elements.get(index),
            _ => None,
        }
    }

    /// The elements of an array (nothing for any other value).
    #[must_use]
    pub fn elements(&self) -> &[Self] {
        match self {
            Self::Array(elements) => elements,
            _ => &[],
        }
    }

    /// The members of an object, in insertion order (nothing for any
    /// other value).
    #[must_use]
    pub fn members(&self) -> &[(String, Self)] {
        match self {
            Self::Object(members) => members,
            _ => &[],
        }
    }

    /// The value an RFC 6901 JSON Pointer names (`""` is this value,
    /// `"/a/0"` the first element of member `a`).
    #[must_use]
    pub fn pointer(&self, pointer: &str) -> Option<&Self> {
        let mut here = self;
        for token in pointer::tokens(pointer)? {
            here = match here {
                Self::Object(_) => here.get(&token)?,
                Self::Array(elements) => elements.get(pointer::array_index(&token)?)?,
                _ => return None,
            };
        }
        Some(here)
    }

    /// The value an RFC 6901 JSON Pointer names, mutably — the way to
    /// change one value deep inside a document.
    #[must_use]
    pub fn pointer_mut(&mut self, pointer: &str) -> Option<&mut Self> {
        let mut here = self;
        for token in pointer::tokens(pointer)? {
            here = match here {
                Self::Object(_) => here.get_mut(&token)?,
                Self::Array(elements) => elements.get_mut(pointer::array_index(&token)?)?,
                _ => return None,
            };
        }
        Some(here)
    }

    /// Apply `patch` to this value as a JSON Merge Patch (RFC 7386): an
    /// object in the patch is merged member by member, a `null` member
    /// removes the member of that name, and anything else replaces what
    /// was there.
    ///
    /// This is how configuration is layered: defaults, then a platform's
    /// overrides, then the user's, each naming only what it changes. Of
    /// patch members sharing a name, the last is the one applied (the
    /// one a reader would take). The patch is walked with a work list,
    /// so a patch built in code may nest arbitrarily deep.
    pub fn merge(&mut self, patch: &Self) {
        let mut pending: Vec<(&mut Self, &Self)> = vec![(self, patch)];
        while let Some((target, patch)) = pending.pop() {
            let Self::Object(changes) = patch else {
                *target = patch.clone();
                continue;
            };
            if !matches!(target, Self::Object(_)) {
                *target = Self::object();
            }
            // The change each name gets: the last member of that name.
            let mut effective: BTreeMap<&str, &Self> = BTreeMap::new();
            for (name, change) in changes {
                effective.insert(name, change);
            }
            for (name, change) in &effective {
                if change.is_null() {
                    target.remove(name);
                } else if target.get(name).is_none() {
                    target.set(name, Self::Null);
                }
            }
            if let Self::Object(members) = target {
                // The member a lookup finds is the last of its name.
                for (name, value) in members.iter_mut().rev() {
                    if let Some(change) = effective.remove(name.as_str())
                        && !change.is_null()
                    {
                        pending.push((value, change));
                    }
                }
            }
        }
    }

    /// This value as a boolean.
    #[must_use]
    pub const fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// This value as a string.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value),
            _ => None,
        }
    }

    /// This value as an unsigned whole number, if it is one exactly.
    #[must_use]
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Number(Number::UInt(value)) => Some(*value),
            Self::Number(Number::Int(value)) => u64::try_from(*value).ok(),
            _ => None,
        }
    }

    /// This value as a signed whole number, if it is one exactly.
    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Number(Number::Int(value)) => Some(*value),
            Self::Number(Number::UInt(value)) => i64::try_from(*value).ok(),
            _ => None,
        }
    }

    /// This value as a double. Whole numbers beyond 2^53 are rounded to
    /// the nearest double.
    #[must_use]
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(Number::Float(value)) => Some(*value),
            // The nearest double is the documented answer for the
            // integers a double cannot hold.
            #[expect(clippy::cast_precision_loss)]
            Self::Number(Number::UInt(value)) => Some(*value as f64),
            #[expect(clippy::cast_precision_loss)]
            Self::Number(Number::Int(value)) => Some(*value as f64),
            _ => None,
        }
    }

    /// Sort every object's members by the bytes of their names, all the
    /// way down. Members sharing a name keep their relative order.
    pub fn sort_keys(&mut self) {
        // An explicit work list: a tree built in code may be deeper than
        // the call stack is.
        let mut pending = vec![self];
        while let Some(node) = pending.pop() {
            match node {
                Self::Array(elements) => pending.extend(elements.iter_mut()),
                Self::Object(members) => {
                    members.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
                    pending.extend(members.iter_mut().map(|(_, value)| value));
                }
                _ => {}
            }
        }
    }

    /// Append this value to `out`.
    ///
    /// # Errors
    ///
    /// [`WriteError::TooDeep`] if the tree nests deeper than the reader
    /// will read. Nothing else can fail: a tree cannot hold a non-finite
    /// number unless one was put into [`Number::Float`] by hand, which
    /// is [`WriteError::NumberNotFinite`].
    pub fn write(
        &self,
        out: &mut String,
        options: WriteOptions,
        order: KeyOrder,
    ) -> Result<(), WriteError> {
        let mut writer = Writer::new(out, options);
        self.emit(&mut writer, order)?;
        writer.finish()
    }

    fn emit(&self, writer: &mut Writer<'_>, order: KeyOrder) -> Result<(), WriteError> {
        // Recursion is bounded: the writer refuses to open more than
        // `MAX_DEPTH` containers, and this descends once per container.
        match self {
            Self::Null => writer.null(),
            Self::Bool(value) => writer.bool(*value),
            Self::Number(Number::UInt(value)) => writer.u64(*value),
            Self::Number(Number::Int(value)) => writer.i64(*value),
            Self::Number(Number::Float(value)) => writer.f64(*value),
            Self::String(value) => writer.str(value),
            Self::Array(elements) => {
                writer.begin_array()?;
                for element in elements {
                    element.emit(writer, order)?;
                }
                writer.end_array()
            }
            Self::Object(members) => {
                writer.begin_object()?;
                match order {
                    KeyOrder::Inserted => {
                        for (name, value) in members {
                            writer.key(name)?;
                            value.emit(writer, order)?;
                        }
                    }
                    KeyOrder::Sorted => {
                        let mut sorted: Vec<&(String, Self)> = members.iter().collect();
                        // Stable, so the last of equal names stays last.
                        sorted.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
                        for (at, (name, value)) in sorted.iter().enumerate() {
                            let shadowed = sorted.get(at + 1).is_some_and(|next| next.0 == *name);
                            if !shadowed {
                                writer.key(name)?;
                                value.emit(writer, order)?;
                            }
                        }
                    }
                }
                writer.end_object()
            }
        }
    }

    /// This value as text with no whitespace and sorted member names.
    ///
    /// A tree the writer refuses (nested too deeply, or holding a float
    /// that is not finite) gives `null`; use
    /// [`write`](Self::write) to see the refusal.
    #[must_use]
    pub fn to_compact(&self) -> String {
        self.to_text(WriteOptions::COMPACT)
    }

    /// This value as indented text with sorted member names and a final
    /// line feed.
    ///
    /// A tree the writer refuses (nested too deeply, or holding a float
    /// that is not finite) gives `null`; use
    /// [`write`](Self::write) to see the refusal.
    #[must_use]
    pub fn to_pretty(&self) -> String {
        self.to_text(WriteOptions::PRETTY)
    }

    fn to_text(&self, options: WriteOptions) -> String {
        let mut out = String::new();
        if self.write(&mut out, options, KeyOrder::Sorted).is_err() {
            out.clear();
            out.push_str("null");
            if options.trailing_newline {
                out.push('\n');
            }
        }
        out
    }
}

/// The exact form of a parsed number.
fn number_from(value: Value<'_>) -> Result<Number, JsonError> {
    let text = value.text();
    let spelled_whole = !text.bytes().any(|byte| matches!(byte, b'.' | b'e' | b'E'));
    if spelled_whole {
        if text.starts_with('-') {
            match value.as_i64() {
                // "-0" is the one whole spelling whose sign an integer
                // cannot keep.
                Ok(0) => return Ok(Number::Float(-0.0)),
                Ok(whole) => return Ok(Number::Int(whole)),
                Err(_) => {}
            }
        } else if let Ok(whole) = value.as_u64() {
            return Ok(Number::UInt(whole));
        }
    }
    value.as_f64().map(Number::Float)
}

impl From<bool> for Tree {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<&str> for Tree {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl From<String> for Tree {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<&String> for Tree {
    fn from(value: &String) -> Self {
        Self::String(value.clone())
    }
}

macro_rules! tree_from_unsigned {
    ($($kind:ty),*) => {$(
        impl From<$kind> for Tree {
            fn from(value: $kind) -> Self {
                Self::Number(Number::UInt(u64::from(value)))
            }
        }
    )*};
}

macro_rules! tree_from_signed {
    ($($kind:ty),*) => {$(
        impl From<$kind> for Tree {
            fn from(value: $kind) -> Self {
                let value = i64::from(value);
                match u64::try_from(value) {
                    Ok(unsigned) => Self::Number(Number::UInt(unsigned)),
                    Err(_) => Self::Number(Number::Int(value)),
                }
            }
        }
    )*};
}

tree_from_unsigned!(u8, u16, u32, u64);
tree_from_signed!(i8, i16, i32, i64);

impl From<usize> for Tree {
    fn from(value: usize) -> Self {
        Self::Number(Number::UInt(u64::try_from(value).unwrap_or(u64::MAX)))
    }
}

/// NaN and the infinities, which JSON cannot spell, become `null`.
impl From<f64> for Tree {
    fn from(value: f64) -> Self {
        if value.is_finite() {
            Self::Number(Number::Float(value))
        } else {
            Self::Null
        }
    }
}

/// The double nearest the single's own shortest decimal spelling, so
/// `0.1_f32` is written `0.1`. NaN and the infinities become `null`.
impl From<f32> for Tree {
    fn from(value: f32) -> Self {
        if !value.is_finite() {
            return Self::Null;
        }
        let mut text = String::new();
        // Writing a float into a `String` cannot fail.
        let _ = write!(text, "{value:e}");
        text.parse::<f64>()
            .map_or(Self::Null, |double| Self::Number(Number::Float(double)))
    }
}

impl<T: Into<Self>> From<Vec<T>> for Tree {
    fn from(values: Vec<T>) -> Self {
        Self::Array(values.into_iter().map(Into::into).collect())
    }
}

/// `None` is `null`.
impl<T: Into<Self>> From<Option<T>> for Tree {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Null, Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_built_tree_is_written_deterministically_and_reads_back_equal() {
        let tree = Tree::object()
            .with("zeta", 1_u8)
            .with(
                "alpha",
                vec![Tree::from(-3_i32), Tree::from(2.5_f64), Tree::Null],
            )
            .with("name", "hull \"A\"")
            .with(
                "nested",
                Tree::object().with("on", true).with("ratio", 0.1_f32),
            )
            .with("big", u64::MAX);
        let compact = tree.to_compact();
        assert_eq!(
            compact,
            r#"{"alpha":[-3,2.5,null],"big":18446744073709551615,"name":"hull \"A\"","nested":{"on":true,"ratio":0.1},"zeta":1}"#
        );

        // The same members added in another order give the same text.
        let mut other = Tree::object();
        other
            .set("big", u64::MAX)
            .set(
                "nested",
                Tree::object().with("ratio", 0.1_f32).with("on", true),
            )
            .set("name", "hull \"A\"")
            .set(
                "alpha",
                vec![Tree::from(-3_i32), Tree::from(2.5_f64), Tree::Null],
            )
            .set("zeta", 9_u8)
            .set("zeta", 1_u8);
        assert_eq!(other.to_compact(), compact);
        assert_eq!(other.len(), 5, "setting a member twice keeps one");

        // Through the reader and back: equal trees once the order is
        // normalised, and identical text.
        let pretty = tree.to_pretty();
        let mut back = Tree::parse(pretty.as_bytes()).expect("the writer's output parses");
        let mut sorted = tree.clone();
        sorted.sort_keys();
        back.sort_keys();
        assert_eq!(back, sorted);
        assert_eq!(back.to_pretty(), pretty);

        let mut inserted = String::new();
        tree.write(&mut inserted, WriteOptions::COMPACT, KeyOrder::Inserted)
            .expect("writes");
        assert!(inserted.starts_with(r#"{"zeta":1,"alpha""#));
    }

    #[test]
    fn numbers_keep_their_exact_form() {
        let tree = Tree::parse(
            br"[0, -0, 18446744073709551615, -9223372036854775808, 1.0, 3e2, 18446744073709551616, true]",
        )
        .expect("numbers");
        let kinds: Vec<Number> = tree
            .elements()
            .iter()
            .filter_map(|element| match element {
                Tree::Number(number) => Some(*number),
                _ => None,
            })
            .collect();
        assert_eq!(kinds[0], Number::UInt(0));
        assert!(matches!(kinds[1], Number::Float(zero) if zero.is_sign_negative()));
        assert_eq!(kinds[2], Number::UInt(u64::MAX));
        assert_eq!(kinds[3], Number::Int(i64::MIN));
        assert_eq!(kinds[4], Number::Float(1.0));
        assert_eq!(kinds[5], Number::Float(300.0));
        assert!(matches!(kinds[6], Number::Float(_)));
        assert_eq!(
            tree.to_compact(),
            "[0,-0.0,18446744073709551615,-9223372036854775808,1.0,300.0,18446744073709552000.0,true]"
        );
        assert!(Tree::parse(b"1e999").is_err());
        assert_eq!(Tree::from(f64::NAN), Tree::Null);
        assert_eq!(Tree::from(Some(3_u32)).as_u64(), Some(3));
        assert_eq!(Tree::from(-1_i64).as_i64(), Some(-1));
        assert_eq!(Tree::from(-1_i64).as_u64(), None);
    }

    #[test]
    fn editing_lookup_and_pointers() {
        let mut tree =
            Tree::parse(br#"{"a": {"b/c": [10, 20, {"~": true}]}, "a": {"x": 1}, "list": []}"#)
                .expect("a document");
        // The last of a duplicated name wins, as in the reader.
        assert_eq!(tree.pointer("/a/x").and_then(Tree::as_u64), Some(1));
        assert_eq!(
            tree.remove("a").and_then(|a| a.get("x").cloned()),
            Some(Tree::from(1_u8))
        );
        assert!(tree.get("a").is_none());

        tree.set(
            "a",
            Tree::object().with("b/c", vec![Tree::from(10_u8), Tree::from(20_u8)]),
        );
        assert_eq!(tree.pointer("/a/b~1c/1").and_then(Tree::as_u64), Some(20));
        assert_eq!(tree.pointer(""), Some(&tree));
        assert!(tree.pointer("/a/b~1c/2").is_none());
        assert!(tree.pointer("/a/b~1c/01").is_none());
        assert!(tree.pointer("a").is_none());

        tree.get_mut("list").unwrap().push("x").push(2_u8);
        assert_eq!(tree.pointer("/list/0").and_then(Tree::as_str), Some("x"));
        assert_eq!(tree.get("list").map(Tree::len), Some(2));
        *tree.pointer_mut("/list/0").unwrap() = Tree::from(false);
        assert_eq!(tree.pointer("/list/0").and_then(Tree::as_bool), Some(false));
        assert!(tree.pointer_mut("/list/9").is_none());

        // Layered configuration: the patch names only what it changes.
        let mut config =
            Tree::parse(br#"{"video": {"width": 1280, "vsync": true}, "lang": "en", "mods": [1]}"#)
                .expect("defaults");
        let patch = Tree::parse(br#"{"video": {"width": 1920, "vsync": null, "hdr": {"on": true, "x": null}}, "mods": []}"#)
            .expect("overrides");
        config.merge(&patch);
        assert_eq!(
            config.to_compact(),
            r#"{"lang":"en","mods":[],"video":{"hdr":{"on":true},"width":1920}}"#
        );
        config.merge(&Tree::from(3_u8));
        assert_eq!(config, Tree::from(3_u8));

        // Deeper than the reader reads is refused by the writer.
        let mut deep = Tree::Null;
        for _ in 0..=crate::MAX_DEPTH {
            deep = Tree::Array(vec![deep]);
        }
        let mut out = String::new();
        assert_eq!(
            deep.write(&mut out, WriteOptions::COMPACT, KeyOrder::Sorted),
            Err(WriteError::TooDeep {
                limit: crate::MAX_DEPTH
            })
        );
    }

    #[test]
    fn an_owned_tree_gives_up_its_parts_by_value() {
        let mut tree =
            Tree::parse(br#"{"name": "renew", "list": [1, "two", {"x": null}]}"#).unwrap();
        // A subtree moved out of a borrowed tree.
        let list = tree.get_mut("list").map(Tree::take).unwrap();
        assert_eq!(tree.get("list"), Some(&Tree::Null));
        let mut elements = list.into_elements().unwrap();
        assert_eq!(elements.len(), 3);
        let object = elements.pop().unwrap();
        assert_eq!(
            object.into_members().unwrap(),
            [("x".to_owned(), Tree::Null)]
        );
        let two = elements.pop().unwrap();
        assert_eq!(two.into_string().unwrap(), "two");
        // The wrong kind comes back untouched.
        let one = elements.pop().unwrap();
        let one = one.into_string().unwrap_err();
        assert_eq!(one.as_u64(), Some(1));
        let one = one.into_members().unwrap_err().into_elements().unwrap_err();
        assert_eq!(one, Tree::from(1_u64));
        let members = tree.into_members().unwrap();
        assert_eq!(members[0].0, "name");
    }

    #[test]
    #[expect(
        clippy::manual_assert_eq,
        reason = "a failing assert_eq! would print a million-deep tree through the recursive Debug"
    )]
    fn a_tree_deeper_than_the_stack_clones_compares_and_drops() {
        // Far deeper than any thread's stack could recurse through.
        let depth = 1_000_000;
        let mut deep = Tree::Null;
        for level in 0..depth {
            deep = if level % 2 == 0 {
                Tree::Array(vec![deep, Tree::from(level)])
            } else {
                Tree::object().with("x", deep)
            };
        }
        let copy = deep.clone();
        assert!(copy == deep);
        let mut other = copy.clone();
        other.set("y", Tree::Null);
        assert!(other != deep);
        drop(other);
        drop(copy);
        // A patch as deep merges into a tree as deep without recursion.
        let mut target = Tree::object();
        target.merge(&deep);
        assert!(target == deep);
        drop(target);
        drop(deep);
        // Shallow values still compare and clone as before.
        let small = Tree::object().with("a", vec![1_u8, 2]).with("b", "c");
        assert_eq!(small.clone(), small);
        assert_ne!(small, Tree::object().with("a", vec![1_u8, 2]));
        assert_ne!(Tree::from(1_u8), Tree::from(1.0_f64));
    }

    /// A small deterministic generator: no clock, no dependency.
    struct Xorshift(u64);

    impl Xorshift {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, bound: u64) -> usize {
            usize::try_from(self.next() % bound).unwrap()
        }

        fn text(&mut self) -> String {
            // Quotes, escapes, controls, two- to four-byte characters.
            const ALPHABET: [char; 16] = [
                'a', 'Z', '7', ' ', '"', '\\', '/', '\n', '\t', '\u{0}', '\u{1f}', 'é', 'ş', '日',
                '😀', '\u{2028}',
            ];
            (0..self.below(12))
                .map(|_| ALPHABET[self.below(16)])
                .collect()
        }

        fn tree(&mut self, depth: u32) -> Tree {
            match self.below(if depth >= 4 { 7 } else { 9 }) {
                0 => Tree::Null,
                1 => Tree::Bool(self.below(2) == 0),
                2 => Tree::Number(Number::UInt(self.next() >> self.below(64))),
                3 => Tree::Number(Number::Int(-i64::try_from(self.next() >> 1).unwrap() - 1)),
                4 | 5 => Tree::from(f64::from_bits(self.next())),
                6 => Tree::String(self.text()),
                7 => Tree::Array((0..self.below(5)).map(|_| self.tree(depth + 1)).collect()),
                _ => {
                    let mut object = Tree::object();
                    for _ in 0..self.below(5) {
                        let key = self.text();
                        let value = self.tree(depth + 1);
                        object.set(&key, value);
                    }
                    object
                }
            }
        }
    }

    /// Whatever is built, every layout and both escaping modes read back
    /// through the reader as the same document, bit for bit.
    #[test]
    fn generated_documents_survive_the_writer_and_the_reader() {
        use crate::write::Indent;
        let mut random = Xorshift(0x2545_F491_4F6C_DD1D);
        for round in 0..300 {
            let mut tree = random.tree(0);
            tree.sort_keys();
            for (indent, ascii_only) in [
                (Indent::Compact, false),
                (Indent::Spaces(3), true),
                (Indent::Tab, false),
            ] {
                let options = WriteOptions {
                    indent,
                    ascii_only,
                    trailing_newline: ascii_only,
                };
                let mut text = String::new();
                tree.write(&mut text, options, KeyOrder::Inserted)
                    .expect("a tree of bounded depth");
                assert!(!ascii_only || text.is_ascii());
                let mut back = Tree::parse(text.as_bytes()).unwrap();
                back.sort_keys();
                // The canonical text shows the difference when there is
                // one; the trees themselves must be equal too.
                assert_eq!(back.to_compact(), tree.to_compact(), "round {round}");
                assert_eq!(back, tree, "round {round}");
            }
        }
    }
}
