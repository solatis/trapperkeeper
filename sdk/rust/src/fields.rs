//! The trait through which a struct type lists its fields, and the
//! description of one field.
// Temporary: only the tests find the places of fields, which read the
// descriptions, until code outside the tests runs rules over a slice of
// structs.
#![cfg_attr(not(test), expect(dead_code))]

use crate::leaf::{Footprint, InPlaceValue, Leaf, LeafValue, NullableLeaf};

/// How a field holds its leaf value: plain, as an `Option`, or as a
/// `Nullable`.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Value {
    Plain(Leaf),
    Option(Leaf),
    Nullable(NullableLeaf),
}

impl Value {
    /// Returns the size and the alignment of the field's type.
    pub(crate) fn footprint(&self) -> Footprint {
        match self {
            Self::Plain(l) => l.plain,
            Self::Option(l) => l.option,
            Self::Nullable(n) => n.footprint,
        }
    }
}

/// What a struct field holds: a leaf value, or a nested struct.
#[derive(Debug, Clone, Copy)]
pub(crate) enum FieldKind {
    Value(Value),
    // A nested struct, described by its own list of fields, whose offsets
    // count from the start of the nested struct.
    Struct(&'static [StructField]),
}

/// One field of a struct: the key that rules use for it, its byte offset in
/// the struct and its type. The key may differ from the Rust field name, so
/// that a rule can name a field `customerId` or `type`.
#[derive(Debug, Clone, Copy)]
pub struct StructField {
    pub(crate) key: &'static str,
    pub(crate) offset: usize,
    pub(crate) kind: FieldKind,
}

impl StructField {
    /// Returns a field of type `T` at `offset`, which rules read as `key`.
    #[must_use]
    pub const fn plain<T: LeafValue>(key: &'static str, offset: usize) -> Self {
        Self {
            key,
            offset,
            kind: FieldKind::Value(Value::Plain(T::LEAF)),
        }
    }

    /// Returns a field of type `Option<T>`. The adapter copies it once per
    /// batch.
    #[must_use]
    pub const fn option<T: LeafValue>(key: &'static str, offset: usize) -> Self {
        Self {
            key,
            offset,
            kind: FieldKind::Value(Value::Option(T::LEAF)),
        }
    }

    /// Returns a field of type `Nullable<T>`. The adapter reads it in place.
    #[must_use]
    pub const fn nullable<T: InPlaceValue>(key: &'static str, offset: usize) -> Self {
        Self {
            key,
            offset,
            kind: FieldKind::Value(Value::Nullable(T::NULLABLE)),
        }
    }

    /// Returns a nested struct at `offset`, whose own fields are `fields`.
    #[must_use]
    pub const fn nested(key: &'static str, offset: usize, fields: &'static [StructField]) -> Self {
        Self {
            key,
            offset,
            kind: FieldKind::Struct(fields),
        }
    }
}

/// A struct type that lists the fields that rules may read. The adapter reads
/// a field's memory at its offset as the type that its constructor names.
///
/// # Safety
///
/// For each `StructField` of `FIELDS`, `offset` is the offset in `Self` of a
/// field of the type that the constructor names: `T` for `plain::<T>`,
/// `Option<T>` for `option::<T>`, `Nullable<T>` for `nullable::<T>`, and for
/// `nested` a type whose fields the given list describes under this same
/// contract. Every listed field is aligned for its type, so a
/// `#[repr(packed)]` struct can implement the trait only when each field it
/// lists has an alignment of 1, such as a `u8` or a `bool`.
/// `core::mem::offset_of!` gives the offset.
pub unsafe trait Fields {
    const FIELDS: &'static [StructField];
}
