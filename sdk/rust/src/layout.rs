//! Finds, once per struct type, which struct field each rule field names and
//! where that field lies in the struct.

use std::fmt;
use std::marker::PhantomData;

use trapperkeeper_engine::Segment;
use trapperkeeper_engine::plan::{FieldNode, FieldTree};

use crate::fields::{FieldKind, Fields, Nested, StructField, Value};
use crate::leaf::{FindPayload, Footprint};

/// One step from a record toward the struct that holds a field. The base of a
/// hop is the record, or the struct under the last `Option` hop before it.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Hop {
    /// The flag of a `Nullable`, at this offset from the base. A byte that is
    /// not zero means that the `Nullable` and every field under it are
    /// missing. The `Nullable` lies at a fixed offset, so the base stays.
    Flag(usize),
    /// An `Option` struct at this offset from the base. Its `S`, which
    /// `find_payload` finds per record, becomes the base of the hops and the
    /// field after it.
    Option {
        offset: usize,
        find_payload: FindPayload,
    },
}

/// Where a field that the rules read lies in a struct, and how `StructBatch`
/// reads it: the route of hops from the record to the field, the field's
/// offset, and its type. The offset counts from the record, or from the
/// struct under the last `Option` hop of the route.
#[derive(Debug, Clone)]
pub(crate) struct Place {
    pub(crate) route: Vec<Hop>,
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

/// Asserts in a debug build that a field of footprint `field` at `offset` lies
/// inside a container of footprint `container` and is aligned for its type.
/// The container is the outer struct, or the struct under the last `Option`
/// struct of the route.
fn debug_assert_fits(offset: usize, field: Footprint, container: Footprint) {
    // The field's last byte must lie inside its container, or the read of the
    // last record runs past the slice.
    debug_assert!(
        offset
            .checked_add(field.size)
            .is_some_and(|end| end <= container.size),
        "a field of {} bytes at offset {} of a struct of {} bytes",
        field.size,
        offset,
        container.size
    );
    // A container lies at an address that is a multiple of its own alignment,
    // so the field is aligned in every record only when its offset is a
    // multiple of its alignment and the container's alignment is at least as
    // large. A packed struct or an array of bytes has alignment 1.
    debug_assert!(
        offset.is_multiple_of(field.align) && container.align >= field.align,
        "a field aligned to {} at offset {} of a struct aligned to {}",
        field.align,
        offset,
        container.align
    );
}

/// Places the fields below `node` among `fields`, which lie at `base` inside a
/// container of footprint `container`, and recurses into each nested struct.
/// `route` holds the hops of every `Nullable` and `Option` struct between the
/// record and `fields`, and `base` counts from the record, or from the struct
/// under the last `Option` hop of `route`. `prefix` is the path from the root
/// to `node`. Fails at a field that ends at a nested struct.
fn place_children(
    node: &FieldNode,
    fields: &'static [StructField],
    base: usize,
    container: Footprint,
    route: &[Hop],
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
                    // `Strided::from_raw` checks only that the first value is
                    // aligned and that the stride suits the type, so it passes
                    // a wrong offset that stays aligned. A debug build also
                    // checks each placed field against its container.
                    debug_assert_fits(offset, value.footprint(), container);
                    let place = match value {
                        // The walk places the value of a `Nullable` leaf as a
                        // plain value under its flag, so the batch treats the
                        // leaf's own flag as it treats the flag of a struct.
                        Value::Nullable(n) => Place {
                            route: [route, &[Hop::Flag(offset + n.layout.flag_offset)]].concat(),
                            offset: offset + n.layout.value_offset,
                            value: Value::Plain(n.leaf),
                        },
                        _ => Place {
                            route: route.to_vec(),
                            offset,
                            value,
                        },
                    };
                    // `find` gives `places` one entry per field of the tree,
                    // and the tree numbers its fields from 0, so `number` lies
                    // inside it.
                    places[number] = Some(place);
                }
                // The children of a value have no field and keep `None`, such
                // as `name.first` where `name` is a text and `tags[0]` where
                // `tags` is a list.
            }
            FieldKind::Struct(nested) => {
                let path = [prefix, std::slice::from_ref(segment)].concat();
                if child.field().is_some() {
                    return Err(StructValue { path });
                }
                match nested {
                    // The nested fields lie at the nested struct's own offset,
                    // so `user.address.city` lies at the sum of three offsets.
                    // The batch reads no byte of a plain struct beside its
                    // fields, and the walk checks each field, so the struct
                    // gets no check of its own.
                    Nested::Plain(inner) => {
                        place_children(child, inner, offset, container, route, &path, places)?;
                    }
                    // The route gains the struct's flag, and the fields of the
                    // struct lie at the offset of the value inside the
                    // `Nullable`.
                    Nested::Nullable(n) => {
                        // The batch reads the flag in place, and the flag lies
                        // outside every field under it, so the debug check
                        // holds the whole `Nullable` to its container.
                        debug_assert_fits(offset, n.layout.footprint, container);
                        let route = [route, &[Hop::Flag(offset + n.layout.flag_offset)]].concat();
                        let value_base = offset + n.layout.value_offset;
                        place_children(
                            child, n.fields, value_base, container, &route, &path, places,
                        )?;
                    }
                    // The route gains the `Option` struct, and the fields of
                    // its `S` count from 0, because `S` becomes the base and
                    // the container.
                    Nested::Option(o) => {
                        debug_assert_fits(offset, o.footprint, container);
                        let hop = Hop::Option {
                            offset,
                            find_payload: o.find_payload,
                        };
                        let route = [route, &[hop]].concat();
                        let start_of_payload = 0;
                        place_children(
                            child,
                            o.fields,
                            start_of_payload,
                            o.payload,
                            &route,
                            &path,
                            places,
                        )?;
                    }
                }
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
        let s = Footprint::of::<S>();
        let no_hops: &[Hop] = &[];
        let root_path: &[Segment] = &[];
        place_children(
            tree.root(),
            S::FIELDS,
            start_of_s,
            s,
            no_hops,
            root_path,
            &mut places,
        )?;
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

    use super::debug_assert_fits;
    use crate::leaf::{Footprint, InPlaceValue, LeafValue};

    /// A struct of 16 bytes, aligned to 4.
    #[repr(C, align(4))]
    struct Block([u8; 16]);

    /// Runs the debug check of a field of footprint `field` at `offset` of a
    /// `Block`.
    fn fits_in_block(offset: usize, field: Footprint) {
        debug_assert_fits(offset, field, Footprint::of::<Block>());
    }

    /// A debug build panics on a placed field that runs past the end of the
    /// struct, where an `Option` or a `Nullable` counts with its own size, on a
    /// misaligned offset, and in a struct whose alignment is below the field's.
    #[test]
    fn a_field_that_does_not_fit_fails_the_debug_check() {
        // Each case fails one condition of the check alone.
        let cases: [(&str, fn()); 5] = [
            ("past_the_end", || fits_in_block(16, u32::LEAF.plain)),
            // An `Option<u32>` takes 8 bytes, so at offset 12 it ends at byte
            // 20 of the 16, where a plain `u32` would fit.
            ("option_past_the_end", || {
                fits_in_block(12, u32::LEAF.option);
            }),
            // A `Nullable<u32>` takes 8 bytes too.
            ("nullable_past_the_end", || {
                fits_in_block(12, u32::NULLABLE.layout.footprint);
            }),
            ("misaligned_offset", || fits_in_block(2, u32::LEAF.plain)),
            // A `[u8; 16]` holds a `u64` at offset 0, and its alignment of 1
            // is below the 8 of a `u64`.
            ("struct_aligned_below_the_field", || {
                debug_assert_fits(0, u64::LEAF.plain, Footprint::of::<[u8; 16]>());
            }),
        ];
        for (name, case) in cases {
            assert!(catch_unwind(case).is_err(), "{name} passed the check");
        }
    }
}
