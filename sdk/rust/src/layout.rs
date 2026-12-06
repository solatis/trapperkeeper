//! Finds, once per struct type, which struct field each rule field names and
//! where that field lies in the struct.

use std::fmt;
use std::marker::PhantomData;
use std::mem::{align_of, size_of};

use trapperkeeper_engine::Segment;
use trapperkeeper_engine::plan::{FieldNode, FieldTree};

use crate::fields::{FieldKind, Fields, StructField, Value};

/// Where a field that the rules read lies in a struct, and how `StructBatch`
/// reads it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Place {
    pub(crate) offset: usize,
    pub(crate) value: Value,
}

/// Writes `path` in the form a rule writes it, such as `user.address.city`.
pub(crate) fn write_path(f: &mut fmt::Formatter<'_>, path: &[Segment]) -> fmt::Result {
    for (i, segment) in path.iter().enumerate() {
        match segment {
            // The first key of a path has no dot before it.
            Segment::Key(key) if i == 0 => write!(f, "{key}")?,
            Segment::Key(key) => write!(f, ".{key}")?,
            // `place_children` skips every index segment, so no path that the
            // crate refuses holds one. The arm keeps the form a rule writes.
            Segment::Index(index) => write!(f, "[{index}]")?,
        }
    }
    Ok(())
}

/// A rule reads a nested struct as a value, such as `user is None` where
/// `user` is a struct. The crate refuses such a rule set, because the engine
/// has no column for a struct. `path` leads from the struct's root to the
/// nested struct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructValue {
    pub path: Vec<Segment>,
}

impl fmt::Display for StructValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a rule reads the nested struct `")?;
        write_path(f, &self.path)?;
        write!(f, "` as a value")
    }
}

impl std::error::Error for StructValue {}

/// Asserts in a debug build that the field at `place` lies inside `S` and is
/// aligned for its type.
fn debug_assert_fits<S>(place: Place) {
    let field = place.value.footprint();
    // The field's last byte must lie inside one struct, or the read of the
    // last record runs past the slice.
    debug_assert!(
        place
            .offset
            .checked_add(field.size)
            .is_some_and(|end| end <= size_of::<S>()),
        "a field of {} bytes at offset {} of a struct of {} bytes",
        field.size,
        place.offset,
        size_of::<S>()
    );
    // A struct lies at an address that is a multiple of its own alignment, so
    // the field is aligned in every record only when its offset is a multiple
    // of its alignment and the struct's alignment is at least as large. A
    // packed struct or an array of bytes has alignment 1.
    debug_assert!(
        place.offset.is_multiple_of(field.align) && align_of::<S>() >= field.align,
        "a field aligned to {} at offset {} of a struct aligned to {}",
        field.align,
        place.offset,
        align_of::<S>()
    );
}

/// Places the fields below `node` among `fields`, which lie at `base` in `S`,
/// and recurses into each nested struct. `prefix` is the path from the root
/// to `node`. Fails at a field that ends at a nested struct.
fn place_children<S>(
    node: &FieldNode,
    fields: &'static [StructField],
    base: usize,
    prefix: &[Segment],
    places: &mut [Option<Place>],
) -> Result<(), StructValue> {
    for (segment, child) in node.children() {
        // An index segment selects an element of a list, and a struct has no
        // elements, so the segment and every field below it keep `None`.
        let Segment::Key(key) = segment else {
            continue;
        };
        // A key that the struct lacks keeps `None`. An impl may list one key
        // for two fields, and the rules then read the first that it lists.
        let Some(field) = fields.iter().find(|f| f.key == key) else {
            continue;
        };
        let offset = base + field.offset;
        match field.kind {
            FieldKind::Value(value) => {
                if let Some(number) = child.field() {
                    let place = Place { offset, value };
                    // `Strided::from_raw` checks only that the first value is
                    // aligned and that the stride suits the type, so it passes
                    // a wrong offset that stays aligned. A debug build also
                    // checks each placed field against the size of `S`.
                    debug_assert_fits::<S>(place);
                    // `find` gives `places` one entry per field of the tree,
                    // and the tree numbers its fields from 0, so `number` lies
                    // inside it.
                    places[number] = Some(place);
                }
                // The children of a value have no field and keep `None`, such
                // as `name.first` where `name` is a text and `tags[0]` where
                // `tags` is a list.
            }
            FieldKind::Struct(inner) => {
                let path = [prefix, std::slice::from_ref(segment)].concat();
                if child.field().is_some() {
                    return Err(StructValue { path });
                }
                // The nested fields lie at the nested struct's own offset, so
                // `user.address.city` lies at the sum of three offsets.
                place_children::<S>(child, inner, offset, &path, places)?;
            }
        }
    }
    Ok(())
}

/// The place in `S` of each field that a rule set reads, in the order of the
/// field numbers, and `None` for a field that `S` does not have.
pub(crate) struct FieldPlaces<S> {
    places: Vec<Option<Place>>,
    // Ties the places to the struct type whose offsets they hold, so a batch
    // over a slice of another type does not compile. `fn() -> S` holds no
    // `S`, so the places are `Send` and `Sync` whatever `S` is.
    struct_type: PhantomData<fn() -> S>,
}

impl<S: Fields> FieldPlaces<S> {
    /// Finds the place in `S` of each field of `tree`. Fails at the first
    /// field whose path ends at a nested struct.
    pub(crate) fn find(tree: &FieldTree) -> Result<Self, StructValue> {
        // A field that the walk does not reach keeps `None`, so the engine
        // reads it as missing on every record.
        let mut places = vec![None; tree.paths().len()];
        let start_of_s = 0;
        place_children::<S>(tree.root(), S::FIELDS, start_of_s, &[], &mut places)?;
        Ok(Self {
            places,
            struct_type: PhantomData,
        })
    }

    /// Returns the place of each field, in the order of the field numbers.
    pub(crate) fn places(&self) -> &[Option<Place>] {
        &self.places
    }
}

// The check that these tests run exists in a debug build only.
#[cfg(all(test, debug_assertions))]
mod tests {
    use std::panic::catch_unwind;

    use super::{Place, debug_assert_fits};
    use crate::fields::Value;
    use crate::leaf::{InPlaceValue, LeafValue};

    /// A struct of 16 bytes, aligned to 4.
    #[repr(C, align(4))]
    struct Block([u8; 16]);

    /// A place of a plain `T` at `offset`.
    fn plain<T: LeafValue>(offset: usize) -> Place {
        Place {
            offset,
            value: Value::Plain(T::LEAF),
        }
    }

    /// A debug build panics on a placed field that runs past the end of the
    /// struct, where an `Option` or a `Nullable` counts with its own size, on a
    /// misaligned offset, and in a struct whose alignment is below the field's.
    #[test]
    fn a_field_that_does_not_fit_fails_the_debug_check() {
        // Each case fails one condition of the check alone.
        let cases: [(&str, fn()); 5] = [
            ("past_the_end", || {
                debug_assert_fits::<Block>(plain::<u32>(16));
            }),
            // An `Option<u32>` takes 8 bytes, so at offset 12 it ends at byte
            // 20 of the 16, where a plain `u32` would fit.
            ("option_past_the_end", || {
                let value = Value::Option(u32::LEAF);
                debug_assert_fits::<Block>(Place { offset: 12, value });
            }),
            // A `Nullable<u32>` takes 8 bytes too.
            ("nullable_past_the_end", || {
                let value = Value::Nullable(u32::NULLABLE);
                debug_assert_fits::<Block>(Place { offset: 12, value });
            }),
            ("misaligned_offset", || {
                debug_assert_fits::<Block>(plain::<u32>(2));
            }),
            // A `[u8; 16]` holds a `u64` at offset 0, and its alignment of 1
            // is below the 8 of a `u64`.
            ("struct_aligned_below_the_field", || {
                debug_assert_fits::<[u8; 16]>(plain::<u64>(0));
            }),
        ];
        for (name, case) in cases {
            assert!(catch_unwind(case).is_err(), "{name} passed the check");
        }
    }
}
