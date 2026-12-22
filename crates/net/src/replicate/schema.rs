//! What an entity is made of, and the set of entities one tick holds.

use core::fmt;
use std::sync::Arc;

use renew_fixed::Digest;

use crate::codec::signed_fits;

use super::quantize::{field_to_signed, low_mask, signed_to_field};

/// The most entity types one schema may describe.
pub const MAX_TYPES: usize = 256;

/// The most fields one entity type may have.
pub const MAX_FIELDS: usize = 64;

/// Why a field or type description was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchemaError {
    /// A field width outside `1..=64`.
    FieldBits {
        /// The width asked for.
        bits: u32,
    },
    /// A delta width that is zero or not narrower than the field.
    DeltaBits {
        /// The delta width asked for.
        delta_bits: u32,
        /// The field's width.
        bits: u32,
    },
    /// A largest legal value that does not fit the field's width.
    MaxValue {
        /// The value asked for.
        max: u64,
        /// The field's width.
        bits: u32,
    },
    /// A type with more than [`MAX_FIELDS`] fields.
    TooManyFields {
        /// Fields given.
        count: usize,
    },
    /// A schema with more than [`MAX_TYPES`] types.
    TooManyTypes,
}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::FieldBits { bits } => write!(f, "a field of {bits} bits is outside 1..=64"),
            Self::DeltaBits { delta_bits, bits } => write!(
                f,
                "a {delta_bits}-bit delta must be at least one bit and narrower than its {bits}-bit field"
            ),
            Self::MaxValue { max, bits } => write!(f, "{max} does not fit {bits} bits"),
            Self::TooManyFields { count } => {
                write!(
                    f,
                    "{count} fields is more than the {MAX_FIELDS} a type may have"
                )
            }
            Self::TooManyTypes => write!(f, "a schema holds at most {MAX_TYPES} types"),
        }
    }
}

impl core::error::Error for SchemaError {}

/// One field of an entity type: its width on the wire, an optional short
/// delta, and its largest legal value.
///
/// Values are unsigned integers of `bits` bits; quantise first (see
/// [`super::RangeQuantizer`]) and store signed values in two's complement
/// (see [`super::signed_to_field`]). A changed field whose difference from
/// the baseline fits `delta_bits` bits of two's complement is sent as that
/// difference. Differences are taken modulo `2^bits`, so they wrap rather
/// than overflow, which suits angles and two's complement fields alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldSpec {
    bits: u8,
    delta_bits: u8,
    max: u64,
}

impl FieldSpec {
    /// A field of `bits` bits, sent whole whenever it changes, any value
    /// of that width legal.
    ///
    /// # Errors
    /// [`SchemaError::FieldBits`] outside `1..=64`.
    pub fn new(bits: u32) -> Result<Self, SchemaError> {
        let Some(width) = u8::try_from(bits).ok().filter(|b| (1..=64).contains(b)) else {
            return Err(SchemaError::FieldBits { bits });
        };
        Ok(Self {
            bits: width,
            delta_bits: 0,
            max: low_mask(bits),
        })
    }

    /// The same field, sending a change as a `delta_bits`-bit signed
    /// difference when it fits.
    ///
    /// # Errors
    /// [`SchemaError::DeltaBits`] unless `1 <= delta_bits < bits`.
    pub fn with_delta(self, delta_bits: u32) -> Result<Self, SchemaError> {
        let bits = self.bits();
        match u8::try_from(delta_bits) {
            Ok(width) if width >= 1 && u32::from(width) < bits => Ok(Self {
                delta_bits: width,
                ..self
            }),
            _ => Err(SchemaError::DeltaBits { delta_bits, bits }),
        }
    }

    /// The same field with a largest legal value below its width's: a
    /// reader refuses anything above it, which closes an enumeration.
    ///
    /// # Errors
    /// [`SchemaError::MaxValue`] when `max` does not fit the width.
    pub fn with_max(self, max: u64) -> Result<Self, SchemaError> {
        if max > low_mask(self.bits()) {
            return Err(SchemaError::MaxValue {
                max,
                bits: self.bits(),
            });
        }
        Ok(Self { max, ..self })
    }

    /// Width on the wire.
    #[must_use]
    pub const fn bits(&self) -> u32 {
        self.bits as u32
    }

    /// Width of the short delta, if the field has one.
    #[must_use]
    pub const fn delta_bits(&self) -> Option<u32> {
        if self.delta_bits == 0 {
            None
        } else {
            Some(self.delta_bits as u32)
        }
    }

    /// The largest legal value.
    #[must_use]
    pub const fn max(&self) -> u64 {
        self.max
    }

    /// The difference from `old` to `new` modulo the field width, as a
    /// signed value, when the field has a delta and the difference fits it.
    pub(crate) fn delta(&self, old: u64, new: u64) -> Option<i64> {
        let delta_bits = self.delta_bits()?;
        let wrapped = signed_to_field(
            field_to_signed(new, 64).wrapping_sub(field_to_signed(old, 64)),
            self.bits(),
        );
        let delta = field_to_signed(wrapped, self.bits());
        signed_fits(delta, delta_bits).then_some(delta)
    }

    /// `old` moved by a signed difference, modulo the field width.
    pub(crate) const fn apply_delta(&self, old: u64, delta: i64) -> u64 {
        signed_to_field(field_to_signed(old, 64).wrapping_add(delta), self.bits())
    }

    /// Bits an update of this field from `old` to `new` costs, the
    /// changed bit included.
    pub(crate) fn update_bits(&self, old: u64, new: u64) -> u32 {
        if old == new {
            return 1;
        }
        match (self.delta_bits(), self.delta(old, new)) {
            (Some(delta_bits), Some(_)) => delta_bits.saturating_add(2),
            (Some(_), None) => self.bits().saturating_add(2),
            (None, _) => self.bits().saturating_add(1),
        }
    }
}

/// An entity type: an index into a [`Schema`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EntityType(u16);

impl EntityType {
    /// The type with this index.
    #[must_use]
    pub const fn new(index: u16) -> Self {
        Self(index)
    }

    /// The type's index in its schema.
    #[must_use]
    pub const fn index(self) -> u16 {
        self.0
    }
}

/// Where one type's fields sit in the schema's flat field list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    start: usize,
    len: usize,
    /// Bits a whole-entity write of this type costs.
    full_bits: u32,
}

#[derive(Debug, PartialEq, Eq)]
struct SchemaInner {
    fields: Vec<FieldSpec>,
    types: Vec<Layout>,
    digest: u64,
}

/// The entity types a world may hold, each an ordered list of fields.
///
/// Both ends of a connection must hold the same schema; compare
/// [`Schema::digest`] when they meet. Cloning is cheap: the description is
/// shared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schema {
    inner: Arc<SchemaInner>,
}

impl Default for Schema {
    fn default() -> Self {
        Self::new()
    }
}

impl Schema {
    /// A schema with no types.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(SchemaInner {
                fields: Vec::new(),
                types: Vec::new(),
                digest: Digest::new().finish(),
            }),
        }
    }

    /// Adds a type with these fields, in wire order, and returns its id.
    ///
    /// # Errors
    /// [`SchemaError::TooManyFields`] past [`MAX_FIELDS`] and
    /// [`SchemaError::TooManyTypes`] past [`MAX_TYPES`].
    pub fn add_type(&mut self, fields: &[FieldSpec]) -> Result<EntityType, SchemaError> {
        if fields.len() > MAX_FIELDS {
            return Err(SchemaError::TooManyFields {
                count: fields.len(),
            });
        }
        let index = self.inner.types.len();
        let id = u16::try_from(index)
            .ok()
            .filter(|_| index < MAX_TYPES)
            .ok_or(SchemaError::TooManyTypes)?;
        let mut inner = SchemaInner {
            fields: self.inner.fields.clone(),
            types: self.inner.types.clone(),
            digest: 0,
        };
        let full_bits = fields
            .iter()
            .map(FieldSpec::bits)
            .fold(0u32, u32::saturating_add);
        inner.types.push(Layout {
            start: inner.fields.len(),
            len: fields.len(),
            full_bits,
        });
        inner.fields.extend_from_slice(fields);
        let mut digest = Digest::new();
        digest.write_len(inner.types.len());
        for layout in &inner.types {
            digest.write_len(layout.len);
        }
        for field in &inner.fields {
            digest.write_u32(field.bits());
            digest.write_u32(field.delta_bits().unwrap_or(0));
            digest.write_u64(field.max());
        }
        inner.digest = digest.finish();
        self.inner = Arc::new(inner);
        Ok(EntityType(id))
    }

    /// How many types the schema describes.
    #[must_use]
    pub fn type_count(&self) -> usize {
        self.inner.types.len()
    }

    /// The fields of a type, in wire order.
    #[must_use]
    pub fn fields(&self, ty: EntityType) -> Option<&[FieldSpec]> {
        let layout = self.inner.types.get(usize::from(ty.0))?;
        self.inner
            .fields
            .get(layout.start..layout.start.saturating_add(layout.len))
    }

    /// A fingerprint of every type and field: equal on both ends exactly
    /// when the two schemas describe the same wire format.
    #[must_use]
    pub fn digest(&self) -> u64 {
        self.inner.digest
    }

    /// Bits a type id takes on the wire: none for a single type.
    pub(crate) fn type_bits(&self) -> u32 {
        let count = self.inner.types.len();
        let largest = count.saturating_sub(1);
        usize::BITS.saturating_sub(largest.leading_zeros())
    }

    /// Bits the fields of a whole entity of this type cost.
    pub(crate) fn full_bits(&self, ty: EntityType) -> u32 {
        self.inner
            .types
            .get(usize::from(ty.0))
            .map_or(0, |layout| layout.full_bits)
    }
}

/// Why an entity was refused by a [`World`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorldError {
    /// The type is not in the world's schema.
    UnknownType {
        /// The type given.
        ty: EntityType,
    },
    /// The values do not match the type's field count.
    FieldCount {
        /// Fields the type has.
        expected: usize,
        /// Values given.
        found: usize,
    },
    /// A value is above its field's largest legal value.
    ValueOutOfRange {
        /// The field's index within the type.
        field: usize,
        /// The value given.
        value: u64,
        /// The field's largest legal value.
        max: u64,
    },
    /// Entities must be added in strictly ascending id order.
    IdNotAscending {
        /// The id given.
        id: u32,
        /// The id added before it.
        previous: u32,
    },
}

impl fmt::Display for WorldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::UnknownType { ty } => write!(f, "entity type {} is not in the schema", ty.0),
            Self::FieldCount { expected, found } => {
                write!(
                    f,
                    "the type has {expected} fields and {found} values were given"
                )
            }
            Self::ValueOutOfRange { field, value, max } => {
                write!(f, "field {field} holds {value}, above its largest {max}")
            }
            Self::IdNotAscending { id, previous } => {
                write!(f, "entity {id} was added after entity {previous}")
            }
        }
    }
}

impl core::error::Error for WorldError {}

/// One entity of a [`World`], borrowed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntityRef<'a> {
    /// The entity's id, unique within the world.
    pub id: u32,
    /// The entity's type.
    pub ty: EntityType,
    /// The server tick these values are the state as of.
    ///
    /// In a world the server fills, every entity's `since` is the world's
    /// tick. In a sent view or a decoded snapshot it is the tick of the
    /// snapshot that last wrote the entity: an entity a snapshot leaves
    /// alone (unchanged, or deferred by the byte budget) keeps the stamp
    /// of its baseline, except in a snapshot that deferred nothing, which
    /// stamps every entity with its own tick. The values are always exactly the server's state
    /// at tick `since`, so a client that keeps, per entity, the state with
    /// the newest `since` it has seen never moves an entity backwards in
    /// time.
    pub since: u64,
    /// The quantised field values, in the type's field order.
    pub values: &'a [u64],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Slot {
    id: u32,
    ty: EntityType,
    since: u64,
    start: usize,
    len: usize,
}

/// The replicated entities of one tick, sorted by id, with their quantised
/// field values.
///
/// The server fills one each tick (after [`World::begin`]), the client
/// receives one per decoded snapshot. Clearing keeps the buffers, so a
/// world refilled every tick allocates only while it grows.
#[derive(Clone, Debug, Default)]
pub struct World {
    schema: Schema,
    tick: u64,
    slots: Vec<Slot>,
    values: Vec<u64>,
}

impl PartialEq for World {
    fn eq(&self, other: &Self) -> bool {
        self.schema.digest() == other.schema.digest()
            && self.tick == other.tick
            && self.len() == other.len()
            && self.iter().zip(other.iter()).all(|(a, b)| a == b)
    }
}

impl Eq for World {}

impl World {
    /// An empty world of this schema at tick zero.
    #[must_use]
    pub fn new(schema: &Schema) -> Self {
        Self::with_capacity(schema, 0, 0)
    }

    /// An empty world with room for `entities` entities holding `values`
    /// field values between them.
    #[must_use]
    pub fn with_capacity(schema: &Schema, entities: usize, values: usize) -> Self {
        Self {
            schema: schema.clone(),
            tick: 0,
            slots: Vec::with_capacity(entities),
            values: Vec::with_capacity(values),
        }
    }

    /// The schema the world's entities follow.
    #[must_use]
    pub const fn schema(&self) -> &Schema {
        &self.schema
    }

    /// The simulation tick this world is the state of.
    #[must_use]
    pub const fn tick(&self) -> u64 {
        self.tick
    }

    /// Empties the world for a new tick, keeping its buffers.
    pub fn begin(&mut self, tick: u64) {
        self.tick = tick;
        self.slots.clear();
        self.values.clear();
    }

    /// Adds an entity, stamped with the world's tick. Ids must be added in
    /// strictly ascending order.
    ///
    /// # Errors
    /// [`WorldError`] for an unknown type, a wrong field count, a value
    /// above its field's maximum, or an id out of order. A refused entity
    /// leaves the world as it was.
    pub fn push(&mut self, id: u32, ty: EntityType, values: &[u64]) -> Result<(), WorldError> {
        if let Some(last) = self.slots.last()
            && id <= last.id
        {
            return Err(WorldError::IdNotAscending {
                id,
                previous: last.id,
            });
        }
        let fields = self
            .schema
            .fields(ty)
            .ok_or(WorldError::UnknownType { ty })?;
        if fields.len() != values.len() {
            return Err(WorldError::FieldCount {
                expected: fields.len(),
                found: values.len(),
            });
        }
        for (field, (spec, &value)) in fields.iter().zip(values).enumerate() {
            if value > spec.max() {
                return Err(WorldError::ValueOutOfRange {
                    field,
                    value,
                    max: spec.max(),
                });
            }
        }
        self.push_trusted(id, ty, self.tick, values);
        Ok(())
    }

    /// Adds an entity whose values the caller has already validated
    /// against this schema, in ascending id order, stamped `since`.
    pub(crate) fn push_trusted(&mut self, id: u32, ty: EntityType, since: u64, values: &[u64]) {
        self.slots.push(Slot {
            id,
            ty,
            since,
            start: self.values.len(),
            len: values.len(),
        });
        self.values.extend_from_slice(values);
    }

    /// How many entities the world holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether the world holds no entities.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// The entity at position `index` in id order.
    #[must_use]
    pub fn entry(&self, index: usize) -> Option<EntityRef<'_>> {
        let slot = self.slots.get(index)?;
        let values = self
            .values
            .get(slot.start..slot.start.saturating_add(slot.len))?;
        Some(EntityRef {
            id: slot.id,
            ty: slot.ty,
            since: slot.since,
            values,
        })
    }

    /// The entity with this id.
    #[must_use]
    pub fn get(&self, id: u32) -> Option<EntityRef<'_>> {
        let index = self.slots.binary_search_by_key(&id, |slot| slot.id).ok()?;
        self.entry(index)
    }

    /// Every entity, in ascending id order.
    pub fn iter(&self) -> impl Iterator<Item = EntityRef<'_>> + '_ {
        (0..self.slots.len()).filter_map(|index| self.entry(index))
    }

    /// A fingerprint of the tick and every entity, in id order.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut digest = Digest::new();
        self.write_digest(&mut digest);
        digest.finish()
    }

    /// Folds the tick and every entity into `digest`.
    pub(crate) fn write_digest(&self, digest: &mut Digest) {
        digest.write_u64(self.schema.digest());
        digest.write_u64(self.tick);
        digest.write_len(self.slots.len());
        for entity in self.iter() {
            digest.write_u32(entity.id);
            digest.write_u16(entity.ty.0);
            digest.write_u64(entity.since);
            for &value in entity.values {
                digest.write_u64(value);
            }
        }
    }
}
