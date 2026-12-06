//! The trait through which a struct type lists its fields, and the
//! description of one field.

use crate::leaf::{
    FindPayload, Footprint, InPlaceValue, Leaf, LeafList, LeafValue, ListValue, NullableLayout,
    NullableLeaf, option_payload,
};

/// How a field holds what a rule reads as one value: a leaf value plain, as an
/// `Option` or as a `Nullable`, or a list of leaf values plain or as an
/// `Option`. A leaf value has no fields of its own, such as a number or a
/// text.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Value {
    Plain(Leaf),
    Option(Leaf),
    Nullable(NullableLeaf),
    List(LeafList),
    OptionList(LeafList),
}

impl Value {
    /// Returns the size and the alignment of the field's type.
    pub(crate) fn footprint(&self) -> Footprint {
        match self {
            Self::Plain(l) => l.plain,
            Self::Option(l) => l.option,
            Self::Nullable(n) => n.layout.footprint,
            Self::List(l) => l.plain,
            Self::OptionList(l) => l.option,
        }
    }
}

/// A field of type `Nullable<S>`: the fields of `S` and the layout of
/// `Nullable<S>`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NullableNested {
    pub(crate) fields: &'static [StructField],
    pub(crate) layout: NullableLayout,
}

/// A field of type `Option<S>`: the fields of `S`, the footprints of
/// `Option<S>` and of `S`, and the function that finds the `S` of a record.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OptionNested {
    pub(crate) fields: &'static [StructField],
    pub(crate) footprint: Footprint,
    pub(crate) payload: Footprint,
    pub(crate) find_payload: FindPayload,
}

/// A nested struct and how its field holds it: plainly, as a `Nullable`, or
/// as an `Option`. Each struct is described by its own list of fields, whose
/// offsets count from the start of that struct.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Nested {
    Plain(&'static [StructField]),
    Nullable(NullableNested),
    Option(OptionNested),
}

/// What a struct field holds: a value that a rule reads whole, such as a leaf
/// value or a list, or a nested struct.
#[derive(Debug, Clone, Copy)]
pub(crate) enum FieldKind {
    Value(Value),
    Struct(Nested),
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

    /// Returns a field of type `Option<T>`. Rust fixes no layout for
    /// `Option<T>`, so the crate copies the field each time it reads a slice
    /// of structs. A `Nullable` field costs no such copy.
    #[must_use]
    pub const fn option<T: LeafValue>(key: &'static str, offset: usize) -> Self {
        Self {
            key,
            offset,
            kind: FieldKind::Value(Value::Option(T::LEAF)),
        }
    }

    /// Returns a field of type `Nullable<T>`. The crate reads it where it lies
    /// in the slice of structs.
    #[must_use]
    pub const fn nullable<T: InPlaceValue>(key: &'static str, offset: usize) -> Self {
        Self {
            key,
            offset,
            kind: FieldKind::Value(Value::Nullable(T::NULLABLE)),
        }
    }

    /// Returns a list field of type `L`, such as `Vec<u32>`, `&[String]` or
    /// `Vec<Option<f64>>`, which rules read as `key`. The crate copies its
    /// elements each time it reads a slice of structs.
    #[must_use]
    pub const fn list<L: ListValue>(key: &'static str, offset: usize) -> Self {
        Self {
            key,
            offset,
            kind: FieldKind::Value(Value::List(L::LIST)),
        }
    }

    /// Returns a list field of type `Option<L>`, where `None` means that the
    /// record has no list.
    #[must_use]
    pub const fn option_list<L: ListValue>(key: &'static str, offset: usize) -> Self {
        Self {
            key,
            offset,
            kind: FieldKind::Value(Value::OptionList(L::LIST)),
        }
    }

    /// Returns a nested struct at `offset`, whose own fields are `fields`.
    #[must_use]
    pub const fn nested(key: &'static str, offset: usize, fields: &'static [StructField]) -> Self {
        Self {
            key,
            offset,
            kind: FieldKind::Struct(Nested::Plain(fields)),
        }
    }

    /// Returns a field of type `Nullable<S>` for a struct `S`. Where no
    /// `Option` struct lies above it, the crate reads the numbers and
    /// booleans under it where they lie in the slice of structs, and copies
    /// its other fields as it copies them outside a `Nullable`.
    #[must_use]
    pub const fn nullable_nested<S: Fields>(key: &'static str, offset: usize) -> Self {
        Self {
            key,
            offset,
            kind: FieldKind::Struct(Nested::Nullable(NullableNested {
                fields: S::FIELDS,
                layout: NullableLayout::of::<S>(),
            })),
        }
    }

    /// Returns a field of type `Option<S>` for a struct `S`. Rust fixes no
    /// layout for `Option<S>`, so the crate copies each field that the rules
    /// read under it each time it reads a slice of structs.
    #[must_use]
    pub const fn option_nested<S: Fields>(key: &'static str, offset: usize) -> Self {
        Self {
            key,
            offset,
            kind: FieldKind::Struct(Nested::Option(OptionNested {
                fields: S::FIELDS,
                footprint: Footprint::of::<Option<S>>(),
                payload: Footprint::of::<S>(),
                find_payload: option_payload::<S>,
            })),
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
/// `Option<T>` for `option::<T>`, `Nullable<T>` for `nullable::<T>`, `L` for
/// `list::<L>`, `Option<L>` for `option_list::<L>`, `Nullable<S>` for
/// `nullable_nested::<S>` and `Option<S>` for `option_nested::<S>`, where `S`
/// describes its fields under the same contract. For `nested`, the field is a
/// struct, and the list given to `nested` describes its fields under the same
/// contract, with offsets from the start of the nested struct. Every listed
/// field is aligned for its type, so a `#[repr(packed)]` struct can implement
/// the trait only when each field it lists has an alignment of 1, such as a
/// `u8` or a `bool`.
/// `core::mem::offset_of!` gives the offset.
pub unsafe trait Fields {
    const FIELDS: &'static [StructField];
}
