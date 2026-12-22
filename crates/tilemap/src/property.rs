//! Typed custom properties, as map editors attach them to maps, layers, tiles and objects.

use renew_fixed::{Digest, Fixed, Vec2};

/// A custom property's value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PropertyValue {
    /// `true` or `false`.
    Bool(bool),
    /// A whole number.
    Int(i64),
    /// A number with a fraction, in fixed point.
    Fixed(Fixed),
    /// Text.
    String(String),
    /// A colour as straight (not premultiplied) sRGB bytes, red first.
    Color([u8; 4]),
    /// A path to a file, as written in the source document.
    File(String),
    /// A reference to an object by its id (0 means none).
    ObjectRef(u32),
    /// A point, in layout units.
    Point(Vec2),
    /// A list of values.
    Array(Vec<PropertyValue>),
    /// A named structure of members.
    Class {
        /// The class name.
        class: String,
        /// Its members.
        members: Properties,
    },
}

impl PropertyValue {
    /// The boolean, if this is one.
    #[must_use]
    pub const fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(v) => Some(*v),
            _ => None,
        }
    }

    /// The integer, if this is one.
    #[must_use]
    pub const fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            _ => None,
        }
    }

    /// The number, if this is a fixed-point value or an integer that fits.
    #[must_use]
    pub fn as_fixed(&self) -> Option<Fixed> {
        match self {
            Self::Fixed(v) => Some(*v),
            Self::Int(v) => i32::try_from(*v).ok().map(Fixed::from_int),
            _ => None,
        }
    }

    /// The text, if this is a string or a file path.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(v) | Self::File(v) => Some(v),
            _ => None,
        }
    }

    fn write_digest(&self, d: &mut Digest) {
        // Values nest (arrays, classes); walk with an explicit stack so a deep value cannot
        // exhaust the call stack.
        let mut stack: Vec<&Self> = vec![self];
        while let Some(v) = stack.pop() {
            match v {
                Self::Bool(b) => {
                    d.write_u8(0);
                    d.write_bool(*b);
                }
                Self::Int(i) => {
                    d.write_u8(1);
                    d.write_i64(*i);
                }
                Self::Fixed(f) => {
                    d.write_u8(2);
                    d.write_fixed(*f);
                }
                Self::String(s) => {
                    d.write_u8(3);
                    d.write_str(s);
                }
                Self::Color(c) => {
                    d.write_u8(4);
                    d.write_bytes(c);
                }
                Self::File(s) => {
                    d.write_u8(5);
                    d.write_str(s);
                }
                Self::ObjectRef(id) => {
                    d.write_u8(6);
                    d.write_u32(*id);
                }
                Self::Point(p) => {
                    d.write_u8(7);
                    d.write_vec2(*p);
                }
                Self::Array(items) => {
                    d.write_u8(8);
                    d.write_len(items.len());
                    stack.extend(items.iter().rev());
                }
                Self::Class { class, members } => {
                    d.write_u8(9);
                    d.write_str(class);
                    d.write_len(members.entries.len());
                    for e in members.entries.iter().rev() {
                        stack.push(&e.value);
                    }
                    for e in &members.entries {
                        d.write_str(&e.name);
                    }
                }
            }
        }
    }
}

/// Named custom properties, kept sorted by name so iteration and digests have one order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Properties {
    entries: Vec<Entry>,
}

/// One named value.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    name: String,
    value: PropertyValue,
}

impl Properties {
    /// No properties.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Properties from name and value pairs in any order; where a name repeats, the last value
    /// wins. Sorts once, so building from `n` pairs costs `n log n` (inserting one at a time
    /// with [`set`](Self::set) costs up to `n` squared).
    #[must_use]
    pub fn from_entries(entries: Vec<(String, PropertyValue)>) -> Self {
        let mut entries: Vec<Entry> = entries
            .into_iter()
            .map(|(name, value)| Entry { name, value })
            .collect();
        // Stable, so equal names keep their order and the last one can be kept.
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let mut out: Vec<Entry> = Vec::with_capacity(entries.len());
        for e in entries {
            match out.last_mut() {
                Some(last) if last.name == e.name => *last = e,
                _ => out.push(e),
            }
        }
        Self { entries: out }
    }

    /// How many properties there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn find(&self, name: &str) -> Result<usize, usize> {
        self.entries.binary_search_by(|e| e.name.as_str().cmp(name))
    }

    /// The value named `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&PropertyValue> {
        self.find(name).ok().map(|i| &self.entries[i].value)
    }

    /// Set `name` to `value`, returning the value it replaced.
    pub fn set(&mut self, name: &str, value: PropertyValue) -> Option<PropertyValue> {
        match self.find(name) {
            Ok(i) => Some(core::mem::replace(&mut self.entries[i].value, value)),
            Err(i) => {
                self.entries.insert(
                    i,
                    Entry {
                        name: name.to_owned(),
                        value,
                    },
                );
                None
            }
        }
    }

    /// Remove `name`, returning its value.
    pub fn remove(&mut self, name: &str) -> Option<PropertyValue> {
        self.find(name).ok().map(|i| self.entries.remove(i).value)
    }

    /// Every property, sorted by name.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &PropertyValue)> {
        self.entries.iter().map(|e| (e.name.as_str(), &e.value))
    }

    /// The boolean named `name`, if there is one.
    #[must_use]
    pub fn bool(&self, name: &str) -> Option<bool> {
        self.get(name).and_then(PropertyValue::as_bool)
    }

    /// The integer named `name`, if there is one.
    #[must_use]
    pub fn int(&self, name: &str) -> Option<i64> {
        self.get(name).and_then(PropertyValue::as_int)
    }

    /// The text named `name`, if there is one.
    #[must_use]
    pub fn str(&self, name: &str) -> Option<&str> {
        self.get(name).and_then(PropertyValue::as_str)
    }

    pub(crate) fn write_digest(&self, d: &mut Digest) {
        d.write_len(self.entries.len());
        for e in &self.entries {
            d.write_str(&e.name);
            e.value.write_digest(d);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn properties_stay_sorted_and_digest_by_content() {
        let mut a = Properties::new();
        a.set("speed", PropertyValue::Int(3));
        a.set("name", PropertyValue::String("door".into()));
        let mut b = Properties::new();
        b.set("name", PropertyValue::String("door".into()));
        b.set("speed", PropertyValue::Int(3));
        assert_eq!(a, b);
        let names: Vec<_> = a.iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["name", "speed"]);
        let digest = |p: &Properties| {
            let mut d = Digest::new();
            p.write_digest(&mut d);
            d.finish()
        };
        assert_eq!(digest(&a), digest(&b));
        b.set("speed", PropertyValue::Int(4));
        assert_ne!(digest(&a), digest(&b));
        assert_eq!(b.int("speed"), Some(4));
        assert_eq!(b.remove("speed"), Some(PropertyValue::Int(4)));
        assert_eq!(b.len(), 1);
    }
}
