//! The engine's columns over a slice of structs, a batch. The adapter reads
//! numbers and booleans in place. For texts, `Option` values and lists it
//! writes buffers that the batch owns, once per batch.

use trapperkeeper_engine::column::Column;

use crate::fields::{Fields, Value};
use crate::layout::{FieldPlaces, Place};
use crate::leaf::{Copied, CopiedList, ReadPlain, RecordMemory};

/// The column of one field of a batch: read in place from the slice, built
/// from what the batch wrote, or a list over the elements that the batch
/// wrote.
enum FieldColumn<'a> {
    InPlace(Column<'a>),
    Copied(Copied<'a>),
    List(CopiedList<'a>),
}

/// Reads or copies the field at `place` of each record. A number or a
/// boolean, plain or `Nullable`, is read in place. Rust fixes no layout for
/// `String`, `&str` or `Option<T>`, so every text and every `Option` is
/// written once per batch, and every list is copied once per batch.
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
        // SAFETY: the caller promises the field.
        Value::List(list) => FieldColumn::List(unsafe { (list.copy)(records, at) }),
        // SAFETY: the caller promises the field.
        Value::OptionList(list) => FieldColumn::List(unsafe { (list.copy_option)(records, at) }),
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

    /// Builds one column per field of the rule set, in the order of the field
    /// numbers and `None` for a field that the struct does not have, and
    /// passes them to `f`.
    pub(crate) fn with_columns<R>(&self, f: impl FnOnce(&[Option<Column<'_>>]) -> R) -> R {
        // A list column borrows its element column for as long as the list
        // column lives, so the function builds the element columns first, in
        // a local that outlives the call of `f`.
        //
        // 1. It builds the element column of each list field.
        // 2. It builds the column of each field, a list column over the
        //    element column of step 1 where the field is a list.
        // 3. It passes the columns to `f`.

        // 1. build the element columns
        let elements = self
            .fields
            .iter()
            .map(|field| match field {
                Some(FieldColumn::List(list)) => Some(list.all_elements()),
                _ => None,
            })
            .collect::<Vec<_>>();

        // 2. build the columns
        let columns = self
            .fields
            .iter()
            .zip(&elements)
            .map(|(field, element)| {
                field.as_ref().map(|f| match f {
                    FieldColumn::InPlace(column) => *column,
                    FieldColumn::Copied(copied) => copied.column(),
                    // Step 1 built an element column for each list field, so
                    // `element` holds one here.
                    FieldColumn::List(list) => {
                        list.column(element.as_ref().expect("a list field has its elements"))
                    }
                })
            })
            .collect::<Vec<_>>();

        // 3. pass the columns
        f(&columns)
    }
}

#[cfg(test)]
mod tests {
    use super::{FieldColumn, StructBatch};
    use crate::layout::FieldPlaces;
    use crate::tests::{TestRecord, VALUE_PATHS, every_value_field};

    /// Each number and boolean field, plain or `Nullable`, is read in place,
    /// and each text, `Option` and list field is written per batch.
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
            // The name of a test field says its shape: a key that starts with
            // `o` is an `Option` or an `Option` of a list, a key that starts
            // with `l` is a list, and `p_string` and `p_str` are the plain
            // texts. `tag`, `inner.deep.x` and `customerId` are plain ints.
            let copied = key.starts_with('o')
                || key.starts_with('l')
                || *key == "p_string"
                || *key == "p_str";
            let in_place = matches!(field, Some(FieldColumn::InPlace(_)));
            assert_eq!(in_place, !copied, "{key}");
        }
    }
}
