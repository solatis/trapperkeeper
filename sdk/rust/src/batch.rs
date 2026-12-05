//! The engine's columns over a slice of structs, a batch. The adapter reads
//! numbers and booleans in place. For texts and `Option` values it writes
//! buffers that the batch owns, once per batch.
// Temporary: only the tests build a `StructBatch`, until code outside the
// tests runs rules over a slice of structs.
#![cfg_attr(not(test), expect(dead_code))]

use trapperkeeper_engine::column::Column;

use crate::fields::{Fields, Value};
use crate::layout::{FieldPlaces, Place};
use crate::leaf::{Copied, ReadPlain, RecordMemory};

/// The column of one field of a batch: read in place from the slice, or built
/// from what the batch wrote.
enum FieldColumn<'a> {
    InPlace(Column<'a>),
    Copied(Copied<'a>),
}

/// Reads or copies the field at `place` of each record. A number or a
/// boolean, plain or `Nullable`, is read in place. Rust fixes no layout for
/// `String`, `&str` or `Option<T>`, so every text and every `Option` is
/// written once per batch.
///
/// # Safety
///
/// Each record holds the field that `place` describes, aligned for its type,
/// and the width of a record is a multiple of the field's alignment.
unsafe fn read_field(records: RecordMemory<'_>, place: Place) -> FieldColumn<'_> {
    let at = place.offset;
    match place.value {
        Value::Plain(leaf) => match leaf.read_plain {
            // SAFETY: the caller promises the field.
            ReadPlain::InPlace(read) => FieldColumn::InPlace(unsafe { read(records, at) }),
            // SAFETY: the caller promises the field.
            ReadPlain::Copy(write) => FieldColumn::Copied(unsafe { write(records, at) }),
        },
        // SAFETY: the caller promises the field.
        Value::Option(leaf) => FieldColumn::Copied(unsafe { (leaf.copy_option)(records, at) }),
        // SAFETY: the caller promises the field.
        Value::Nullable(n) => FieldColumn::InPlace(unsafe { (n.read)(records, at) }),
    }
}

/// The columns of the fields that a rule set reads, over one slice of
/// structs.
pub(crate) struct StructBatch<'a> {
    // A rule set may read no field that the struct has, and then no column
    // holds the number of records.
    rows: usize,
    fields: Vec<Option<FieldColumn<'a>>>,
}

impl<'a> StructBatch<'a> {
    /// Reads or copies the fields at `places` from `records`.
    pub(crate) fn read<S: Fields>(places: &FieldPlaces<S>, records: &'a [S]) -> Self {
        let memory = RecordMemory::of(records);
        // The engine's plan numbers each field that the rules read, and
        // `places` holds one place per number, in that order. The columns
        // keep that order, which is the order in which the engine takes them.
        let fields = places
            .places()
            .iter()
            .map(|place| {
                // A field that `S` does not have gets no column.
                // SAFETY: `FieldPlaces<S>` holds places of `S`, and `S: Fields`
                // promises an aligned field at each. A record is
                // `size_of::<S>()` wide, a multiple of the alignment of `S`
                // and so of the field's.
                place.map(|p| unsafe { read_field(memory, p) })
            })
            .collect();
        Self {
            rows: records.len(),
            fields,
        }
    }

    /// Returns the number of records.
    pub(crate) fn rows(&self) -> usize {
        self.rows
    }

    /// Returns one column per field of the rule set, in the order of the field
    /// numbers, and `None` for a field that the struct does not have.
    pub(crate) fn columns(&self) -> Vec<Option<Column<'_>>> {
        self.fields
            .iter()
            .map(|field| {
                field.as_ref().map(|f| match f {
                    FieldColumn::InPlace(column) => *column,
                    FieldColumn::Copied(copied) => copied.column(),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{FieldColumn, StructBatch};
    use crate::layout::FieldPlaces;
    use crate::tests::{TestRecord, VALUE_PATHS, every_value_field};

    /// Each number and boolean field, plain or `Nullable`, is read in place,
    /// and each text and `Option` field is written per batch.
    #[test]
    fn only_numbers_and_booleans_plain_or_nullable_are_read_in_place() {
        let program = every_value_field();
        let places =
            FieldPlaces::<TestRecord<'_>>::find(program.fields()).expect("no rule reads a struct");
        // Which way a field is read does not depend on the records, so the
        // batch reads none.
        let batch = StructBatch::read(&places, &[]);
        for (path, field) in program.fields().paths().iter().zip(&batch.fields) {
            let key = VALUE_PATHS
                .iter()
                .find(|p| crate::tests::path(p) == *path)
                .expect("every field is a value field");
            // The name of a test field says its shape: `o_` for an `Option`,
            // and `p_string` and `p_str` for the plain texts. `tag`,
            // `inner.deep.x` and `customerId` are plain ints.
            let copied = key.starts_with("o_") || *key == "p_string" || *key == "p_str";
            let in_place = matches!(field, Some(FieldColumn::InPlace(_)));
            assert_eq!(in_place, !copied, "{key}");
        }
    }
}
